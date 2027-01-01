//! Keep serial output separate from diagnostics across all Linux run modes.
use super::session::{Session, Stage};
use super::*;
use crate::rv32::{Event, system::System};
use crate::terminal::Terminal;
use checkpoint::{Guest, MachineState, State, Target};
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
    target: Target,
    seen: [bool; MARKERS.len()],
    tail: Vec<u8>,
    stopped: bool,
    enabled: bool,
    session: Session,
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
    system: &mut System,
    progress: &mut Progress,
    log: &mut impl Write,
    mode: Mode,
    timeout: Duration,
) -> Result<(), String> {
    let mut terminal = if mode == Mode::Shell {
        Some(Terminal::open("exit")?)
    } else {
        None
    };
    let start = Instant::now();
    let mut stdout = io::stdout().lock();
    let mut poll = start;
    if mode == Mode::Bench && progress.target == Target::Normal && !progress.session.second {
        let counts = system.counts();
        progress.meter.start(&mut system.vm, counts);
    }
    while progress.session.stage == Stage::Interactive || start.elapsed() < timeout {
        if let Some(input) = &mut terminal
            && poll.elapsed() >= Duration::from_millis(5)
        {
            if input.poll(&mut system.console, progress.target == Target::Shell(true))? {
                return Ok(());
            }
            poll = Instant::now();
        }
        match system.next_event()? {
            Event::Shutdown => return progress.session.shutdown(),
            Event::Reboot => {
                progress.session.reboot()?;
                progress.reboot = true;
                return Ok(());
            }
            Event::SystemFailure => return Err("SBI shutdown due to system failure".into()),
            Event::Console => {
                let counts = system.counts();
                let console = &mut system.console;
                let vm = &mut system.vm;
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
                    .observe(mode, console, (&*vm.cpu()).into())?;
                if progress.target == Target::Normal
                    && mode == Mode::Bench
                    && (!workload || step != progress.session.benchmark_step)
                {
                    progress.meter.observe(&progress.session, vm, counts)?;
                }
                if !progress.enabled && progress.session.stage != Stage::Boot {
                    return Err("init started before timer initialization".into());
                }
            }
            Event::TimerSet(deadline) => progress.stopped |= deadline == u64::MAX,
            Event::TimerEnabled if progress.stopped && !progress.enabled => {
                let vm = &mut system.vm;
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
            Event::TimerEnabled => {}
            Event::Budget => system.vm.cpu().blocks_left = BLOCK_LIMIT,
        }
        if progress.target.stop(&progress.session) {
            return Ok(());
        }
    }
    Err(format!(
        "Linux timed out after {timeout:?} at {:?}",
        progress.session.stage
    ))
}

pub(super) fn checkpoint_guest<'d>(
    backend: Backend,
    image: &Image,
    disk: &'d mut File,
    session: Session,
) -> Result<Box<dyn Guest + 'd>, String> {
    let system = System::reset(image, backend, CacheMode::Reuse, Some(disk))?;
    Ok(Box::new((
        system,
        Progress {
            session,
            ..Default::default()
        },
    )))
}

impl Guest for (System<'_>, Progress) {
    fn parts(&mut self) -> (&mut crate::whp::Vm, &mut File) {
        (
            self.0.vm.partition_mut(),
            self.0.disk.as_deref_mut().unwrap(),
        )
    }
    fn state(&mut self) -> State {
        let (s, p) = self;
        let mut cpu = *s.vm.cpu();
        // Backend and translation diagnostics change when the mappings start cold.
        cpu.refills = 0;
        cpu.faults = 0;
        cpu.invalidations = 0;
        cpu.tlb_mask = 0;
        cpu.full_shadow = 0;
        cpu.reuse = Default::default();
        State::new(
            MachineState::Rv32 {
                cpu,
                devices: s.devices.clone(),
                seen: p.seen,
                tail: p.tail.clone(),
                stopped: p.stopped,
                enabled: p.enabled,
            },
            &p.session,
            &s.console,
        )
    }
    fn restore(&mut self, state: &State) {
        let MachineState::Rv32 {
            cpu,
            devices,
            seen,
            tail,
            stopped,
            enabled,
        } = &state.machine
        else {
            unreachable!()
        };
        let (s, p) = self;
        let fresh = s.vm.cpu();
        *fresh = Cpu {
            tlb_mask: fresh.tlb_mask,
            full_shadow: fresh.full_shadow,
            ..*cpu
        };
        s.console = state.console.clone();
        s.devices = devices.clone();
        *p = Progress {
            seen: *seen,
            tail: tail.clone(),
            stopped: *stopped,
            enabled: *enabled,
            session: state.session.clone(),
            ..Default::default()
        };
    }
    fn drive(&mut self, target: Target, log: &mut File) -> Result<checkpoint::Stop, String> {
        let (s, p) = self;
        p.target = target;
        let mode = if matches!(target, Target::Shell(_)) {
            Mode::Shell
        } else {
            Mode::Bench
        };
        boot(s, p, log, mode, SESSION_TIMEOUT)?;
        if p.reboot || p.session.stage == Stage::Shutdown {
            disk::finish(s.disk.as_deref_mut().unwrap())?;
            if !p.session.clean
                || s.counts().errors != 0
                || s.counts().reads == 0
                || s.vm.cpu().external_interrupts == 0
            {
                return Err("RV32 checkpoint shutdown disk checks failed".into());
            }
        }
        Ok(if p.reboot {
            checkpoint::Stop::Reboot
        } else if p.session.stage == Stage::Shutdown {
            checkpoint::Stop::Shutdown
        } else {
            checkpoint::Stop::Paused
        })
    }
}

fn run_one(
    image: &Image,
    backend: Backend,
    dir: &Path,
    mode: Mode,
    cache: CacheMode,
    disk: Option<&mut File>,
    progress: &mut Progress,
) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut log = File::create(dir.join("serial.log")).map_err(|e| e.to_string())?;
    let mut info = File::create(dir.join("status.txt")).map_err(|e| e.to_string())?;
    let mut system = System::reset(image, backend, cache, disk)?;
    println!(
        "--- {} ({} MiB, {cache:?}) ---",
        backend.name(),
        image.cpu.config.ram_bytes >> 20
    );
    let timeout = if mode == Mode::Timer {
        TIMEOUT
    } else {
        SESSION_TIMEOUT
    };
    let result = boot(&mut system, progress, &mut log, mode, timeout).and_then(|()| {
        if let Some(file) = system.disk.as_deref_mut() {
            disk::finish(file)?;
            let counts = system.counts();
            let vm = &mut system.vm;
            if counts.errors != 0 || counts.reads == 0 || vm.cpu().external_interrupts == 0 {
                return Err(format!("disk or interrupt checks failed: {counts:?}"));
            }
        }
        Ok(())
    });
    let io = system.counts();
    let vm = &mut system.vm;
    progress.meter.checkpoint(vm, io);
    let c = *vm.cpu();
    let blocks = c.time.wrapping_sub(c.idle_ticks);
    let session = &progress.session;
    let [banner, time, dbcn, clocksource] = progress.seen;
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
    config: whp_bench::Trial,
) -> Result<measure::Meter, String> {
    let mut meter = measure::Meter::default();
    meter.profile.sampling = config.sampling;
    let mut file = if image.cpu.config.has_disk() {
        Some(disk::Platform::Rv32.acquire(seed, dir, mode != Mode::Shell)?)
    } else {
        None
    };
    let mut session = Session::first(file.is_some());
    for i in 1.. {
        let boot_dir = if i == 1 {
            dir.to_owned()
        } else {
            dir.join(format!("boot-{i}"))
        };
        let mut progress = Progress {
            session,
            meter,
            ..Progress::default()
        };
        run_one(
            image,
            backend,
            &boot_dir,
            mode,
            config.cache,
            file.as_mut(),
            &mut progress,
        )?;
        meter = progress.meter;
        if !progress.reboot {
            if let Some(file) = &mut file {
                meter.profile.capture_disk(file)?;
            }
            return Ok(meter);
        }
        session = progress.session.next(mode);
    }
    unreachable!()
}

pub fn run(options: Options<'_>) -> Result<(), String> {
    if options.resume
        || options.save.is_some()
        || options.comparison == Some(Comparison::Checkpoint)
    {
        return checkpoint::run(options);
    }
    let path = options.path;
    let bytes = fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let seed = Path::new(path).with_file_name(if options.arm && options.mode == Mode::Bench {
        "benchmark.ext2"
    } else {
        "rootfs.ext2"
    });
    if options.arm {
        return crate::arm::run_linux(
            &bytes,
            options.backends,
            options.mode,
            options.quick,
            options.disk.then_some(&seed),
            options.comparison,
        );
    }
    let image = load(&bytes, options.mib, options.disk)?;
    if options.mode == Mode::Bench {
        return measure::run(
            &image,
            &seed,
            options.quick,
            options.comparison == Some(super::Comparison::Cache),
            options.comparison == Some(super::Comparison::Whp),
        );
    }
    let mut errors = Vec::new();
    for &backend in options.backends {
        let dir = Path::new("target/misa-linux").join(backend.name());
        if let Err(e) = trial(
            &image,
            backend,
            &dir,
            options.mode,
            &seed,
            CacheMode::Reuse.into(),
        ) {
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
        let code = [0x73, 0, 0, 0, 0x6f, 0, 0, 0];
        let mut image = Image::new(
            Rv32Config::sbi(RAM_SIZE as u32, false),
            0,
            vec![(0, &code)],
            None,
            0,
        )
        .unwrap();
        image.cpu.blocks_left = 2;
        image.cpu.x[10] = b'.' as u32;
        image.cpu.x[16] = 2;
        image.cpu.x[17] = rv32::sbi::DBCN;
        let mut system = System::reset(&image, Backend::Shadow, CacheMode::Reuse, None).unwrap();
        let mut log = Vec::new();
        let error = boot(
            &mut system,
            &mut Progress::default(),
            &mut log,
            Mode::Timer,
            Duration::from_millis(100),
        )
        .unwrap_err();
        assert!(error.contains("timed out"));
        assert_eq!(log, b".");
        assert_eq!(system.vm.cpu().pc, 4);
        assert!(system.vm.cpu().time > 2);
    }
}
