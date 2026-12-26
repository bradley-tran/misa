//! Bounded boot of the pinned kernel. Keep serial output separate from diagnostics.
use super::*;
use crate::machine::Machine;
use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(120);
const MARKERS: [&str; 4] = [
    "Linux version 6.12.123 ",
    "SBI TIME extension detected",
    "SBI DBCN extension detected",
    "clocksource: riscv_clocksource:",
];

#[derive(Default)]
struct Progress {
    seen: [bool; MARKERS.len()],
    tail: Vec<u8>,
    stopped: bool,
    enabled: bool,
}

impl Progress {
    fn observe(&mut self, bytes: &[u8]) {
        self.tail.extend_from_slice(bytes);
        for (marker, seen) in MARKERS.iter().zip(&mut self.seen) {
            *seen |= self
                .tail
                .windows(marker.len())
                .any(|window| window == marker.as_bytes());
        }
        // A line may be split across an arbitrary number of DBCN calls.
        let discard = self.tail.len().saturating_sub(64);
        self.tail.drain(..discard);
    }
}

fn boot(
    vm: &mut Machine,
    progress: &mut Progress,
    log: &mut impl Write,
    timeout: Duration,
) -> Result<(), String> {
    let start = Instant::now();
    let mut bytes = Vec::new();
    while start.elapsed() < timeout {
        match vm.enter()? {
            TRANSLATE => {
                vm.translation_miss(false)?;
                continue;
            }
            SBI => {
                let mut cpu = *vm.cpu();
                let timer = cpu.x[17] == sbi::TIME && cpu.x[16] == 0;
                bytes.clear();
                sbi::call(&mut cpu, object::pod::bytes_of_slice(vm.ram()), &mut bytes)
                    .map_err(|e| e.to_string())?;
                *vm.cpu() = cpu;
                if !bytes.is_empty() {
                    log.write_all(&bytes)
                        .map_err(|e| format!("serial log: {e}"))?;
                    io::stdout().write_all(&bytes).map_err(|e| e.to_string())?;
                    progress.observe(&bytes);
                }
                if timer && cpu.deadline == u64::MAX {
                    progress.stopped = true;
                }
            }
            TIMER_ENABLED if progress.stopped => {
                progress.enabled = true;
                if progress.seen.iter().all(|v| *v)
                    && vm.sv32_fetch
                    && vm.cpu().satp & crate::sv32::MODE != 0
                {
                    return Ok(());
                }
                return Err("timer enabled before required Linux boot milestones".into());
            }
            TIMER_ENABLED => {}
            BUDGET => vm.cpu().blocks_left = BLOCK_LIMIT,
            TRAP => return Err("unhandled Linux exception".into()),
            other => return Err(format!("unexpected Linux exit {other:#x}")),
        }
        vm.redispatch()?;
    }
    Err(format!("Linux boot timed out after {timeout:?}"))
}

fn run_one(image: &Image, backend: Backend, dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut log = File::create(dir.join("serial.log")).map_err(|e| e.to_string())?;
    let mut info = File::create(dir.join("status.txt")).map_err(|e| e.to_string())?;
    let mut vm = Machine::linux(backend, image.cpu, |ram| image.install(ram))?;
    let mut progress = Progress::default();
    println!(
        "--- {} ({} MiB) ---",
        backend.name(),
        image.cpu.linux_ram >> 20
    );
    let result = boot(&mut vm, &mut progress, &mut log, TIMEOUT);
    let c = *vm.cpu();
    let [banner, time, dbcn, clocksource] = progress.seen;
    let status = format!(
        "{}\nbanner={banner} sv32={} time={time} dbcn={dbcn} clocksource={clocksource} timer_stopped={} timer_enabled={}\n\
         pc={:#010x} satp={:#010x} stvec={:#010x} sepc={:#010x} scause={:#010x} stval={:#010x}\n\
         sstatus={:#x} sie={:#x} sip={:#x} ticks={} deadline={}\n\
         {} refills={} faults={} invalidations={}\n",
        result.as_ref().err().map_or("PASS", String::as_str),
        vm.sv32_fetch,
        progress.stopped,
        progress.enabled,
        c.pc,
        c.satp,
        c.stvec,
        c.sepc,
        c.scause,
        c.stval,
        c.sstatus,
        c.sie,
        c.sip(),
        c.time,
        c.deadline,
        vm.counters(),
        c.refills,
        c.faults,
        c.invalidations
    );
    info.write_all(status.as_bytes())
        .map_err(|e| e.to_string())?;
    println!(
        "{}: {} at PC {:#010x}, {} blocks ({})",
        backend.name(),
        if result.is_ok() {
            "Linux timer initialized"
        } else {
            "boot failed"
        },
        c.pc,
        c.time,
        dir.display()
    );
    result
}

pub fn run(path: &str, mib: u32, backends: &[Backend]) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let image = Image::load(&bytes, mib)?;
    let mut errors = Vec::new();
    for &backend in backends {
        let dir = Path::new("target/misa-linux").join(backend.name());
        if let Err(e) = run_one(&image, backend, &dir) {
            errors.push(format!("{}: {e}", backend.name()));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serial_markers_span_multiple_calls() {
        let mut p = Progress::default();
        for marker in MARKERS {
            for byte in marker.bytes() {
                p.observe(&[byte]);
            }
        }
        assert_eq!(p.seen, [true; MARKERS.len()]);
        assert!(p.tail.len() <= 64);
    }

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn timeout_preserves_output_and_pc_in_cached_loop() {
        let _guard = crate::machine::WHP
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut cpu = Cpu {
            linux_ram: RAM_SIZE as u32,
            deadline: u64::MAX,
            blocks_left: 2,
            ..Cpu::default()
        };
        cpu.x[10] = b'.' as u32;
        cpu.x[16] = 2;
        cpu.x[17] = sbi::DBCN;
        let mut vm = Machine::linux(Backend::Shadow, cpu, |ram| {
            ram[..8].copy_from_slice(&[0x73, 0, 0, 0, 0x6f, 0, 0, 0]);
        })
        .unwrap();
        let mut log = Vec::new();
        let error = boot(
            &mut vm,
            &mut Progress::default(),
            &mut log,
            Duration::from_millis(100),
        )
        .unwrap_err();
        assert!(error.contains("timed out"));
        assert_eq!(log, b".");
        assert_eq!(vm.cpu().pc, 4);
        assert!(vm.cpu().time > 2);
    }
}
