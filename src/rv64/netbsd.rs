//! Single-user NetBSD sessions on the RV64 SBI board.
use super::board::{Boot, system::Board};
use super::program::Cache;
use crate::{
    abi::{BLOCK_LIMIT, Backend},
    devices::{Console, DISK_BYTES, disk},
    sbi::Event,
    terminal::Terminal,
};
use std::os::windows::fs::OpenOptionsExt;
use std::{
    fs,
    io::{self, Seek, Write},
    path::Path,
    time::{Duration, Instant},
};
mod measure;

// The v0.10.4 full comparison met both boot targets on every backend.
const DEFAULT_CACHE: Cache = Cache::Reuse;

const COMMAND: &[u8] = b"echo shell=$$ && /bin/sh -c 'echo child=$$' && echo child-ok\r";
const WORKLOAD: &[u8] = b"/bin/misa-workload && echo 'MISA workload ok'\r";
const MARKERS: [&str; 4] = [
    "MISA memory begin",
    "MISA memory end",
    "MISA memory ba250d9a",
    "MISA workload ok",
];
const HALT: &[u8] = b"/rescue/halt -pq\r";
const OUTPUT_LIMIT: usize = 16 << 20;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Smoke,
    Shell,
    Bench,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum Stage {
    #[default]
    Boot,
    Root,
    Filesystem,
    Init,
    Shell,
    Parent,
    Child,
    Success,
    Workload(usize),
    Prompt,
    Shutdown,
    PowerOff,
}

#[derive(Default)]
struct Session {
    mode: Mode,
    stage: Stage,
    line: Vec<u8>,
    parent: u32,
    child: u32,
}

impl Session {
    fn observe(&mut self, console: &mut Console) -> Result<(), String> {
        for i in 0..console.output.len() {
            let byte = console.output[i];
            if byte == b'\r' {
                continue;
            }
            if byte == b'\n' {
                let line = String::from_utf8_lossy(&self.line);
                let pid = |prefix: &str| -> Result<u32, String> {
                    line.strip_prefix(prefix)
                        .and_then(|n| n.parse().ok())
                        .filter(|&n| n > 1)
                        .ok_or_else(|| format!("bad PID line: {line}"))
                };
                if self.mode == Mode::Bench && line.starts_with("MISA ") {
                    let Stage::Workload(step) = self.stage else {
                        return Err(format!("unexpected workload marker: {line}"));
                    };
                    if line != MARKERS[step] {
                        return Err(format!("expected {}, got {line}", MARKERS[step]));
                    }
                    self.stage = if step + 1 == MARKERS.len() {
                        Stage::Prompt
                    } else {
                        Stage::Workload(step + 1)
                    };
                }
                match self.stage {
                    Stage::Boot if line.contains("NetBSD 11.1 (GENERIC64)") => {
                        self.stage = Stage::Root
                    }
                    Stage::Root if line.ends_with("root on dk0") => self.stage = Stage::Filesystem,
                    Stage::Filesystem if line.ends_with("root file system type: ffs") => {
                        self.stage = Stage::Init
                    }
                    Stage::Parent if line.starts_with("shell=") => {
                        self.parent = pid("shell=")?;
                        self.stage = Stage::Child;
                    }
                    Stage::Child if line.starts_with("child=") => {
                        self.child = pid("child=")?;
                        if self.child == self.parent {
                            return Err("child reused parent PID".into());
                        }
                        self.stage = Stage::Success;
                    }
                    Stage::Success if line == "child-ok" => self.stage = Stage::Prompt,
                    Stage::Shutdown
                        if self.mode == Mode::Bench && line.ends_with("power off...") =>
                    {
                        self.stage = Stage::PowerOff;
                    }
                    _ => {}
                }
                self.line.clear();
                continue;
            }
            self.line.push(byte);
            if [
                b"panic:".as_slice(),
                b"fatal trap",
                b"fatal exception",
                b"Stopped in ",
                b"db>",
            ]
            .iter()
            .any(|s| self.line.ends_with(s))
            {
                return Err(format!(
                    "kernel failure: {}",
                    String::from_utf8_lossy(&self.line)
                ));
            }
            if self.stage == Stage::Init
                && self.line == b"Enter pathname of shell or RETURN for /rescue/sh: "
            {
                console.enqueue(b"\r")?;
                self.stage = Stage::Shell;
            } else if self.line == b"# " {
                match self.stage {
                    Stage::Shell if self.mode == Mode::Bench => {
                        console.enqueue(WORKLOAD)?;
                        self.stage = Stage::Workload(0);
                    }
                    Stage::Workload(0) => {
                        return Err("missing NetBSD memory workload, rebuild the disk with netbsd/build.ps1".into());
                    }
                    Stage::Shell => {
                        console.enqueue(COMMAND)?;
                        self.stage = Stage::Parent;
                    }
                    Stage::Prompt => {
                        console.enqueue(HALT)?;
                        self.stage = Stage::Shutdown;
                    }
                    _ => return Err(format!("unexpected prompt at {:?}", self.stage)),
                }
            }
        }
        Ok(())
    }

    fn finish(&self) -> Result<(), String> {
        if self.stage == Stage::PowerOff
            || (self.mode == Mode::Smoke && self.stage == Stage::Shutdown)
        {
            Ok(())
        } else {
            Err(format!("early shutdown at {:?}", self.stage))
        }
    }
}

struct Options<'a> {
    kernel: &'a str,
    disk: &'a str,
    mode: Mode,
    quick: bool,
    compare_cache: bool,
    backends: &'static [Backend],
}

impl<'a> Options<'a> {
    fn parse(mut args: &[&'a str]) -> Result<Self, String> {
        let mut kernel = None;
        let mut disk = None;
        let mut mode = None;
        let mut quick = false;
        let mut compare_cache = false;
        let mut selection = None;
        while !args.is_empty() {
            match args {
                ["--disk", file, rest @ ..] if disk.is_none() && !file.starts_with("--") => {
                    disk = Some(*file);
                    args = rest
                }
                ["--backend", name, rest @ ..] if selection.is_none() => {
                    selection = Some(crate::backends(name)?);
                    args = rest
                }
                ["--quick", rest @ ..] if !quick => {
                    quick = true;
                    args = rest
                }
                ["--compare-cache", rest @ ..] if !compare_cache => {
                    compare_cache = true;
                    args = rest
                }
                [flag @ ("--shell" | "--smoke" | "--bench"), rest @ ..] if mode.is_none() => {
                    mode = Some(match *flag {
                        "--shell" => Mode::Shell,
                        "--bench" => Mode::Bench,
                        _ => Mode::Smoke,
                    });
                    args = rest
                }
                [file, rest @ ..] if kernel.is_none() && !file.starts_with("--") => {
                    kernel = Some(*file);
                    args = rest
                }
                _ => return Err(format!("invalid or repeated netbsd argument: {}", args[0])),
            }
        }
        let mode = mode.ok_or("netbsd requires --shell, --smoke or --bench")?;
        let backends = selection.unwrap_or(if mode == Mode::Bench {
            &Backend::ALL
        } else {
            &[Backend::Shadow]
        });
        if quick && mode != Mode::Bench {
            return Err("--quick requires --bench".into());
        }
        if compare_cache && mode != Mode::Bench {
            return Err("--compare-cache requires --bench".into());
        }
        if mode == Mode::Bench && backends != Backend::ALL {
            return Err("--bench requires all four backends".into());
        }
        if mode == Mode::Shell && backends.len() != 1 {
            return Err("--shell requires a single backend".into());
        }
        Ok(Self {
            kernel: kernel.ok_or("netbsd requires a kernel")?,
            disk: disk.ok_or("netbsd requires --disk")?,
            mode,
            quick,
            compare_cache,
            backends,
        })
    }
}

fn execute(
    board: &mut Board,
    session: &mut Session,
    log: &mut impl Write,
    meter: &mut measure::Meter,
) -> Result<(), String> {
    let shell = session.mode == Mode::Shell;
    let mut terminal = shell
        .then(|| Terminal::open("/rescue/halt -pq"))
        .transpose()?;
    let start = Instant::now();
    let mut poll = start;
    let mut stdout = io::stdout().lock();
    let mut bytes = 0usize;
    board.machine.ctx().exec.left = BLOCK_LIMIT;
    if session.mode == Mode::Bench {
        meter.start(board);
    }
    loop {
        if let Some(input) = &mut terminal {
            if poll.elapsed() >= Duration::from_millis(5) {
                input.poll(&mut board.console, false)?;
                poll = Instant::now();
            }
        } else if start.elapsed() >= Duration::from_secs(300) {
            return Err(format!("300 second timeout at {:?}", session.stage));
        }
        match board.next_event()?.ok_or("unexpected timer stop")? {
            Event::Console => {
                let out = &board.console.output;
                bytes += out.len();
                if !shell && bytes > OUTPUT_LIMIT {
                    return Err("console exceeded 16 MiB".into());
                }
                log.write_all(out).map_err(|e| e.to_string())?;
                if session.mode != Mode::Bench {
                    stdout
                        .write_all(out)
                        .and_then(|_| stdout.flush())
                        .map_err(|e| e.to_string())?;
                }
                if !shell {
                    let before = session.stage;
                    session.observe(&mut board.console)?;
                    if session.mode == Mode::Bench && session.stage != before {
                        meter.observe(board, session.stage)?;
                    }
                }
            }
            Event::TimerSet(_) | Event::TimerEnabled => {}
            Event::Budget => board.machine.ctx().exec.left = BLOCK_LIMIT,
            Event::Shutdown => return if shell { Ok(()) } else { session.finish() },
            event => return Err(format!("unexpected {event:?} at {:?}", session.stage)),
        }
    }
}

pub fn run(args: &[&str]) -> Result<(), String> {
    let opts = Options::parse(args)?;
    let kernel = fs::read(opts.kernel).map_err(|e| format!("{}: {e}", opts.kernel))?;
    let boot = Boot::prepare(&kernel, Some("root=dk0 -s"))?;
    let mut seed = fs::File::options()
        .read(true)
        .share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ)
        .open(opts.disk)
        .map_err(|e| format!("{}: {e}", opts.disk))?;
    if seed.metadata().map_err(|e| e.to_string())?.len() != DISK_BYTES {
        return Err("expected a 32 MiB NetBSD disk".into());
    }
    if opts.mode == Mode::Bench {
        return measure::run(&boot, &mut seed, opts.quick, opts.compare_cache);
    }
    round(
        &boot,
        &mut seed,
        opts.mode,
        &measure::schedule(opts.backends, 0, false),
        Path::new("target/misa-netbsd"),
    )?;
    Ok(())
}

// Compare one completed boot at a time against the first in this round.
// Retain the reference bytes, but release its partition before the next boot.
fn round(
    boot: &Boot,
    seed: &mut fs::File,
    mode: Mode,
    trials: &[measure::Trial],
    root: &Path,
) -> Result<Vec<[measure::Sample; 2]>, String> {
    let mut first = None;
    let mut results = Vec::new();
    let mut previous_paging = None;
    for &measure::Trial {
        backend,
        cache,
        compare,
    } in trials
    {
        let name = backend.name();
        let mut dir = root.join(name);
        if compare {
            dir.push(cache.name());
        }
        let mut file = disk::private().map_err(|e| e.to_string())?;
        seed.rewind().map_err(|e| e.to_string())?;
        if io::copy(seed, &mut file).map_err(|e| e.to_string())? != DISK_BYTES {
            return Err("disk changed during copy".into());
        }
        let mut board = Board::with_disk(boot, backend, Some(file), cache)?;
        let mut session = Session {
            mode,
            ..Default::default()
        };
        let mut meter = measure::Meter::default();
        let serial = dir.join("serial.log");
        let log = fs::create_dir_all(&dir)
            .and_then(|_| fs::File::create(&serial))
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        // Keep interactive logs live. Benchmark transcripts fit in the buffer
        // and go to disk after both measurement intervals have ended.
        let mut log =
            io::BufWriter::with_capacity(if mode == Mode::Bench { OUTPUT_LIMIT } else { 0 }, log);
        let result = execute(&mut board, &mut session, &mut log, &mut meter);
        log.flush().map_err(|e| e.to_string())?;
        let result = result.and_then(|()| {
            if mode != Mode::Shell
                && (board.devices.counts.errors != 0
                    || board.devices.counts.reads == 0
                    || board.devices.rx_bytes == 0
                    || board.machine.ctx().sys.external_interrupts == 0)
            {
                Err("missing UART or disk activity, or failed block request".into())
            } else {
                Ok(())
            }
        });
        let m = &mut board.machine;
        let c = m.ctx();
        let pc = c.exec.key;
        let s = c.sys;
        let (x, f, fcsr, reservation, mapped) = (c.x, c.f, c.fcsr, c.reservation, c.sv39_fetch);
        let state = (pc, x, f, fcsr, reservation, s, mapped, c.exec.left);
        let reuse = c.reuse;
        let paging = measure::paging(c);
        let dev = board.devices;
        let reason = match &result {
            Ok(()) => "Shutdown".to_owned(),
            Err(e) => format!("FAIL {e}"),
        };
        let pids = if mode == Mode::Smoke {
            format!(" shell={} child={}", session.parent, session.child)
        } else {
            String::new()
        };
        let summary = format!(
            "{name} {reason} pc={pc:#018x} ticks={} idle_ticks={} timer_interrupts={} external_interrupts={}{pids} rx_bytes={} reads={} errors={} cache={}",
            s.time,
            s.idle_ticks,
            s.timer_interrupts,
            s.external_interrupts,
            dev.rx_bytes,
            dev.counts.reads,
            dev.counts.errors,
            cache.name()
        );
        let ram_crc = crc32fast::hash(m.vm.ram());
        let disk = disk::snapshot(board.disk.as_mut().unwrap())?;
        let disk_crc = crc32fast::hash(&disk);
        let status = format!(
            "{summary}\nram_crc32={ram_crc:08x} disk_crc32={disk_crc:08x}\ntranslations={} bytes={} flushes={} whp_returns={}\n{reuse:?} replacements={} source_full={} paging={paging:?}\nsv39_fetch={mapped} system={s:#x?}\nx={x:#x?}\nf={f:#x?}\nfcsr={fcsr:#x} reservation={reservation:#x}\ndevices={dev:?}\n",
            m.translations,
            m.vm.code_bytes,
            m.vm.cache.flushes,
            m.returns,
            m.vm.cache.replacements,
            m.vm.cache.source_flushes
        );
        fs::write(dir.join("status.txt"), status).map_err(|e| e.to_string())?;
        println!("{summary}");
        result.map_err(|e| format!("{name}: {e} (see {})", dir.display()))?;
        if compare {
            if cache == Cache::Reuse && reuse.hits == 0 {
                return Err(format!("{name}: no RV64 reuse hits"));
            }
            meter.paging.push(paging);
            // Trials for a backend are adjacent, even when their order rotates.
            if let Some((prior, ref work)) = previous_paging
                && prior == backend
                && work != &meter.paging
            {
                return Err(format!("{name}/{}: paging work mismatch", cache.name()));
            }
            previous_paging = Some((backend, meter.paging));
        }
        if trials.len() > 1 {
            let state = (
                meter.boundaries,
                state,
                dev,
                board.console.input,
                fs::read(serial).map_err(|e| e.to_string())?,
            );
            let ram = m.vm.ram();
            if let Some((ref previous, ref memory, ref image)) = first {
                if &state != previous {
                    return Err(format!(
                        "{name}: phase or final CPU, device or console mismatch"
                    ));
                }
                if let Some(i) = ram.iter().zip(memory).position(|(a, b)| a != b) {
                    return Err(format!(
                        "{name}: RAM mismatch at PA {:#x}",
                        s.config.base + i as u64
                    ));
                }
                if &disk != image {
                    return Err(format!("{name}: disk mismatch"));
                }
            } else {
                first = Some((state, ram.to_vec(), disk));
            }
        }
        if mode == Mode::Bench {
            results.push(
                meter
                    .samples
                    .try_into()
                    .map_err(|_| "incomplete NetBSD benchmark")?,
            );
        }
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_seed_and_one_mode_and_one_live_backend() {
        let all =
            Options::parse(&["--backend", "all", "kernel", "--smoke", "--disk", "seed"]).unwrap();
        assert_eq!(all.backends, Backend::ALL);
        let live = Options::parse(&["kernel", "--disk", "seed", "--shell"]).unwrap();
        assert_eq!(live.mode, Mode::Shell);
        assert_eq!(live.backends, &[Backend::Shadow]);
        for args in [
            &["--disk", "seed", "--shell"][..],
            &["kernel", "--smoke"],
            &["kernel", "--disk", "seed"],
            &["kernel", "--disk", "seed", "--shell", "--smoke"],
            &["kernel", "--disk", "seed", "--shell", "--backend", "all"],
            &["kernel", "--disk", "seed", "--smoke", "--disk", "other"],
            &["kernel", "--disk", "seed", "--smoke", "--backend", "bad"],
        ] {
            assert!(Options::parse(args).is_err(), "{args:?}");
        }
    }

    const BOOT: &[u8] = b"NetBSD 11.1 (GENERIC64) #0\r\nroot on dk0\n\
        root file system type: ffs\nEnter pathname of shell or RETURN for /rescue/sh: \r\n# ";

    #[test]
    fn bench_requires_every_backend_and_is_the_only_quick_mode() {
        let args = ["kernel", "--disk", "seed", "--bench"];
        let full = Options::parse(&args).unwrap();
        assert_eq!(full.mode, Mode::Bench);
        assert!(!full.quick && !full.compare_cache);
        assert_eq!(full.backends, Backend::ALL);
        let quick = Options::parse(&[
            "--quick",
            "--compare-cache",
            "kernel",
            "--bench",
            "--disk",
            "seed",
            "--backend",
            "all",
        ])
        .unwrap();
        assert!(quick.quick && quick.compare_cache && quick.backends == Backend::ALL);
        for extra in [
            &["--backend", "tlb256"][..],
            &["--shell"],
            &["--smoke"],
            &["--bench"],
            &["--quick", "--quick"],
            &["--compare-cache", "--compare-cache"],
        ] {
            assert!(Options::parse(&[args.as_slice(), extra].concat()).is_err());
        }
        for mode in ["--shell", "--smoke"] {
            assert!(Options::parse(&["kernel", "--disk", "seed", mode, "--quick"]).is_err());
            assert!(
                Options::parse(&["kernel", "--disk", "seed", mode, "--compare-cache"]).is_err()
            );
        }
    }

    fn workload_start() -> (Session, Console) {
        let mut s = Session {
            mode: Mode::Bench,
            ..Default::default()
        };
        let mut c = Console {
            output: BOOT.to_vec(),
            ..Default::default()
        };
        s.observe(&mut c).unwrap();
        assert_eq!(
            c.input.drain(..).collect::<Vec<_>>(),
            [b"\r".as_slice(), WORKLOAD].concat()
        );
        c.output = [WORKLOAD, b"\n"].concat();
        s.observe(&mut c).unwrap();
        assert_eq!(s.stage, Stage::Workload(0));
        (s, c)
    }

    #[test]
    fn benchmark_requires_checksum_success_prompt_and_poweroff() {
        let (mut s, mut c) = workload_start();
        for line in MARKERS {
            for byte in line.bytes().chain(*b"\r\n") {
                c.output = vec![byte];
                s.observe(&mut c).unwrap();
            }
            assert!(c.input.is_empty() && s.finish().is_err());
        }
        c.output = b"# ".to_vec();
        s.observe(&mut c).unwrap();
        assert_eq!(c.input.drain(..).collect::<Vec<_>>(), HALT);
        assert!(s.finish().is_err());
        c.output = [HALT, b"\n[   1.85] power off...\r\n"].concat();
        s.observe(&mut c).unwrap();
        s.finish().unwrap();
    }

    #[test]
    fn reject_incomplete_or_invalid_memory_trials() {
        for bad in [
            "-sh: /bin/misa-workload: not found\n# ",
            "MISA memory end\n",
            "MISA memory begin\nMISA memory begin\n",
            "MISA memory begin\nMISA memory end\nMISA memory ba250d9b\n",
            "MISA memory begin\nMISA memory end\nMISA memory ba250d9a\n# ",
            "MISA memory begin\nMISA memory end\nMISA memory ba250d9a\nMISA workload ok\nMISA workload ok\n",
            "MISA memory begin\npanic: ",
        ] {
            let (mut s, mut c) = workload_start();
            c.output = bad.into();
            assert!(s.observe(&mut c).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn fragmented_serial_requires_real_child_output_and_second_prompt() {
        let mut s = Session::default();
        let mut c = Console::default();
        for byte in BOOT {
            c.output = vec![*byte];
            s.observe(&mut c).unwrap();
        }
        assert_eq!(
            c.input.drain(..).collect::<Vec<_>>(),
            [b"\r".as_slice(), COMMAND].concat()
        );
        c.output = [COMMAND, b"\nshell=55\r\nchild=103\nchild-ok\r\n"].concat();
        s.observe(&mut c).unwrap();
        assert!(s.finish().is_err() && c.input.is_empty());
        c.output = b"# ".to_vec();
        s.observe(&mut c).unwrap();
        assert_eq!(c.input.drain(..).collect::<Vec<_>>(), HALT);
        s.finish().unwrap();
    }

    #[test]
    fn reject_panic_early_shutdown_echo_and_wrong_pids() {
        for bad in [
            b"panic:".as_slice(),
            b"db>",
            b"shell=1\n",
            b"shell=9\nchild=9\n",
            b"shell=x\n",
            b"# ",
        ] {
            let mut c = Console {
                output: [BOOT, COMMAND, b"\n", bad].concat(),
                ..Default::default()
            };
            assert!(Session::default().observe(&mut c).is_err());
        }
        let mut c = Console {
            output: [BOOT, COMMAND].concat(),
            ..Default::default()
        };
        let mut s = Session::default();
        s.observe(&mut c).unwrap();
        assert!(s.finish().is_err());
        assert!(Session::default().finish().is_err());
    }
}
