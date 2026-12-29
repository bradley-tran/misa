//! Keep serial output separate from diagnostics across all Linux run modes.
use super::*;
use super::{
    session::{Session, Stage},
    terminal::Terminal,
};
use crate::machine::Machine;
use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(120);
const SESSION_TIMEOUT: Duration = Duration::from_secs(300);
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
    session: Session,
    devices: devices::Devices,
    reboot: bool,
    meter: measure::Meter,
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
    mode: Mode,
    timeout: Duration,
    mut disk: Option<&mut File>,
) -> Result<(), String> {
    let mut terminal = if mode == Mode::Shell {
        Some(Terminal::open()?)
    } else {
        None
    };
    let start = Instant::now();
    let mut console = sbi::Console::default();
    let mut stdout = io::stdout().lock();
    let mut poll = start;
    if mode == Mode::Bench && !progress.session.second {
        progress.meter.start(vm, progress.devices.counts);
    }
    while progress.session.stage == Stage::Interactive || start.elapsed() < timeout {
        if let Some(input) = &mut terminal
            && poll.elapsed() >= Duration::from_millis(5)
        {
            input.poll(&mut console)?;
            poll = Instant::now();
        }
        match vm.enter()? {
            TRANSLATE => {
                vm.translation_miss(false)?;
                continue;
            }
            MMIO => {
                let mut cpu = *vm.cpu();
                progress.devices.complete(
                    &mut cpu,
                    object::pod::bytes_of_slice_mut(vm.ram()),
                    disk.as_deref_mut().ok_or("MMIO without disk")?,
                )?;
                *vm.cpu() = cpu;
            }
            SBI => {
                let mut cpu = *vm.cpu();
                let timer = cpu.x[17] == sbi::TIME && cpu.x[16] == 0;
                let action = sbi::call(
                    &mut cpu,
                    object::pod::bytes_of_slice_mut(vm.ram()),
                    &mut console,
                );
                *vm.cpu() = cpu;
                match action {
                    sbi::Action::Shutdown => return progress.session.shutdown(),
                    sbi::Action::Reboot => {
                        if !matches!(progress.session.stage, Stage::Interactive | Stage::Reboot) {
                            return Err(format!(
                                "premature reboot at {:?}",
                                progress.session.stage
                            ));
                        }
                        progress.reboot = true;
                        return Ok(());
                    }
                    sbi::Action::SystemFailure => {
                        return Err("SBI shutdown due to system failure".into());
                    }
                    sbi::Action::Resume => {}
                }
                if !console.output.is_empty() {
                    log.write_all(&console.output)
                        .map_err(|e| format!("serial log: {e}"))?;
                    if mode != Mode::Bench {
                        stdout
                            .write_all(&console.output)
                            .and_then(|_| stdout.flush())
                            .map_err(|e| e.to_string())?;
                    }
                    if !progress.enabled {
                        progress.observe(&console.output);
                    }
                    let step = progress.session.benchmark_step;
                    let workload = progress.session.stage == Stage::Workload;
                    progress
                        .session
                        .observe(mode, &mut console, (&cpu).into())?;
                    if mode == Mode::Bench && (!workload || step != progress.session.benchmark_step)
                    {
                        progress
                            .meter
                            .observe(&progress.session, vm, progress.devices.counts)?;
                    }
                    if !progress.enabled && progress.session.stage != Stage::Boot {
                        return Err("init started before timer initialization".into());
                    }
                }
                if timer && cpu.deadline == u64::MAX {
                    progress.stopped = true;
                }
            }
            TIMER_ENABLED if progress.stopped && !progress.enabled => {
                if !progress.seen.iter().all(|v| *v)
                    || vm.cpu().sv32_fetch == 0
                    || vm.cpu().satp & crate::sv32::MODE == 0
                {
                    return Err("timer enabled before required Linux boot milestones".into());
                }
                progress.enabled = true;
                if mode == Mode::Timer {
                    return Ok(());
                }
            }
            TIMER_ENABLED => {}
            BUDGET => vm.cpu().blocks_left = BLOCK_LIMIT,
            TRAP => return Err("unhandled Linux exception".into()),
            other => return Err(format!("unexpected Linux exit {other:#x}")),
        }
        vm.redispatch()?;
    }
    Err(format!(
        "Linux timed out after {timeout:?} at {:?}",
        progress.session.stage
    ))
}

fn run_one(
    image: &Image,
    backend: Backend,
    dir: &Path,
    mode: Mode,
    cache: CacheMode,
    mut disk: Option<&mut File>,
    progress: &mut Progress,
) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut log = File::create(dir.join("serial.log")).map_err(|e| e.to_string())?;
    let mut info = File::create(dir.join("status.txt")).map_err(|e| e.to_string())?;
    let mut vm = Machine::linux(backend, image.cpu, cache, |ram| image.install(ram))?;
    println!(
        "--- {} ({} MiB, {cache:?}) ---",
        backend.name(),
        image.cpu.linux_ram >> 20
    );
    let timeout = if mode == Mode::Timer {
        TIMEOUT
    } else {
        SESSION_TIMEOUT
    };
    let result = boot(
        &mut vm,
        progress,
        &mut log,
        mode,
        timeout,
        disk.as_deref_mut(),
    )
    .and_then(|()| {
        if let Some(file) = disk {
            disk::finish(file)?;
            let counts = progress.devices.counts;
            if counts.errors != 0 || counts.reads == 0 || vm.cpu().external_interrupts == 0 {
                return Err(format!("disk or interrupt checks failed: {counts:?}"));
            }
        }
        Ok(())
    });
    let c = *vm.cpu();
    let blocks = c.time.wrapping_sub(c.idle_ticks);
    let session = &progress.session;
    let [banner, time, dbcn, clocksource] = progress.seen;
    let io = progress.devices.counts;
    let status = format!(
        "{}\nbanner={banner} sv32={} time={time} dbcn={dbcn} clocksource={clocksource} timer_stopped={} timer_enabled={}\n\
         pc={:#010x} satp={:#010x} stvec={:#010x} sepc={:#010x} scause={:#010x} stval={:#010x}\n\
         sstatus={:#x} sie={:#x} sip={:#x} ticks={} deadline={}\n\
         blocks={blocks} idle_ticks={} timer_interrupts={}\n\
         mode={mode:?} stage={:?} shell_pid={} child_pid={} sleep_ticks={} sleep_irqs={}\n\
         disk={} reboot={} mmio={} external_interrupts={} reads={} writes={} read_bytes={} written_bytes={} flush_requests={} io_errors={}\n\
         {} refills={} faults={} invalidations={}\n\
         cache={cache:?} l2_probes={} l2_hits={} l2_source_mismatches={} l2_fetch_rejections={}\n",
        result.as_ref().err().map_or("PASS", String::as_str),
        c.sv32_fetch != 0,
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
        c.idle_ticks,
        c.timer_interrupts,
        session.stage,
        session.shell.unwrap_or_default(),
        session.child.unwrap_or_default(),
        session.sleep_ticks,
        session.sleep_irqs,
        session.disk,
        progress.reboot,
        io.mmio,
        c.external_interrupts,
        io.reads,
        io.writes,
        io.read_bytes,
        io.written_bytes,
        io.flushes,
        io.errors,
        vm.counters(),
        c.refills,
        c.faults,
        c.invalidations,
        c.reuse.probes,
        c.reuse.hits,
        c.reuse.changed,
        c.reuse.denied
    );
    info.write_all(status.as_bytes())
        .map_err(|e| e.to_string())?;
    println!(
        "{}: {} at PC {:#010x}, {} blocks ({})",
        backend.name(),
        match (&result, mode) {
            (Err(message), _) => message.as_str(),
            (_, Mode::Timer) => "Linux timer initialized",
            _ if progress.reboot => "Linux reboot",
            _ => "Linux shut down",
        },
        c.pc,
        blocks,
        dir.display()
    );
    result
}

pub(super) fn trial(
    image: &Image,
    backend: Backend,
    dir: &Path,
    mode: Mode,
    seed: &Path,
    cache: CacheMode,
) -> Result<Vec<measure::Sample>, String> {
    let mut samples = Vec::new();
    let mut file = if image.cpu.devices != 0 {
        Some(disk::acquire(seed, dir, mode != Mode::Shell)?)
    } else {
        None
    };
    let mut hash = None;
    let token = format!(
        "{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    for i in 1.. {
        let boot_dir = if i == 1 {
            dir.to_owned()
        } else {
            dir.join(format!("boot-{i}"))
        };
        let mut progress = Progress::default();
        progress.session.disk = file.is_some();
        progress.session.second = i > 1 && mode != Mode::Shell;
        progress.session.token = token.clone();
        progress.session.file_hash = hash.take();
        run_one(
            image,
            backend,
            &boot_dir,
            mode,
            cache,
            file.as_mut(),
            &mut progress,
        )?;
        samples.extend(progress.meter.samples);
        if !progress.reboot {
            return Ok(samples);
        }
        hash = progress.session.file_hash;
    }
    unreachable!()
}

pub fn run(options: Options<'_>) -> Result<(), String> {
    let path = options.path;
    let bytes = fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    if options.arm {
        return crate::arm::run_linux(&bytes, options.backends, options.mode, options.quick);
    }
    let image = Image::load(&bytes, options.mib, options.disk)?;
    let seed = Path::new(path).with_file_name("rootfs.ext2");
    if options.mode == Mode::Bench {
        return measure::run(&image, &seed, options.quick, options.compare_cache);
    }
    let mut errors = Vec::new();
    for &backend in options.backends {
        let dir = Path::new("target/misa-linux").join(backend.name());
        if let Err(e) = trial(&image, backend, &dir, options.mode, &seed, CacheMode::Reuse) {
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
        let mut vm = Machine::linux(Backend::Shadow, cpu, CacheMode::Reuse, |ram| {
            ram[..8].copy_from_slice(&[0x73, 0, 0, 0, 0x6f, 0, 0, 0]);
        })
        .unwrap();
        let mut log = Vec::new();
        let error = boot(
            &mut vm,
            &mut Progress::default(),
            &mut log,
            Mode::Timer,
            Duration::from_millis(100),
            None,
        )
        .unwrap_err();
        assert!(error.contains("timed out"));
        assert_eq!(log, b".");
        assert_eq!(vm.cpu().pc, 4);
        assert!(vm.cpu().time > 2);
    }
}
