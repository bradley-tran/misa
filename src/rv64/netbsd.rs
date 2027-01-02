//! Single-user NetBSD sessions on the RV64 SBI board.
use super::board::{Boot, system::Board};
use super::program::Cache;
use crate::{
    abi::{BLOCK_LIMIT, Backend},
    devices::{Console, disk as images},
    sbi::Event,
    terminal::Terminal,
};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
mod disk;
mod measure;

// The v0.10.4 full comparison met both boot targets on every backend.
const DEFAULT_CACHE: Cache = Cache::Reuse;

const COMMAND: &[u8] = b"echo shell=$$ && /bin/sh -c 'echo child=$$' && echo child-ok\r";
// The stock seed has no /dev/dk0. Create the device on a volatile mount
// before updating the real root. NetBSD sys/conf/majors assigns dk 168.
const MOUNT: &[u8] = b"/rescue/mount_tmpfs tmpfs /tmp && /rescue/mknod -m 600 /tmp/dk0 b 168 0 && /rescue/mount_ffs -o update,rw /tmp/dk0 / && /rescue/mount\r";
const SAVE: &[u8] = b"test ! -e /misa-file && echo 'Misa NetBSD 0105' >/misa-file && echo temporary >/tmp/misa-file && /rescue/sync && echo 'MISA saved'\r";
const READ: &[u8] = b"test ! -e /tmp/misa-file && echo 'MISA read' && /rescue/cat /misa-file && echo 'MISA verified'\r";
const REBOOT: &[u8] = b"/rescue/reboot -q\r";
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
    RescueCheck,
    Smoke,
    Shell,
    Disposable,
    Bench,
}

impl Mode {
    fn interactive(self) -> bool {
        matches!(self, Self::Shell | Self::Disposable)
    }

    fn writable(self) -> bool {
        matches!(self, Self::Shell | Self::Smoke)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum Stage {
    #[default]
    Boot,
    Root,
    Filesystem,
    Init,
    Shell,
    Mount,
    Tmpfs,
    Ready,
    Live,
    Parent,
    Child,
    Success,
    Workload(usize),
    Prompt,
    File,
    Contents,
    Verified,
    Reset,
    Shutdown,
    Unmounted,
    Rebooting,
    PowerOff,
}

#[derive(Default)]
struct Session {
    mode: Mode,
    second: bool,
    stage: Stage,
    line: Vec<u8>,
    parent: u32,
    child: u32,
}

impl Session {
    fn live(&self) -> bool {
        self.mode == Mode::Disposable
            || (self.mode == Mode::Shell
                && matches!(
                    self.stage,
                    Stage::Live | Stage::Unmounted | Stage::Rebooting | Stage::PowerOff
                ))
    }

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
                    Stage::Mount if line == "/tmp/dk0 on / type ffs (local)" => {
                        self.stage = Stage::Tmpfs
                    }
                    Stage::Tmpfs if line == "tmpfs on /tmp type tmpfs (local)" => {
                        self.stage = Stage::Ready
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
                    Stage::File if !self.second && line == "MISA saved" => {
                        self.stage = Stage::Reset
                    }
                    Stage::File if self.second && line == "MISA read" => {
                        self.stage = Stage::Contents
                    }
                    Stage::Contents if line == "Misa NetBSD 0105" => self.stage = Stage::Verified,
                    Stage::Verified if line == "MISA verified" => self.stage = Stage::Reset,
                    Stage::Contents | Stage::Verified => {
                        return Err(format!("bad persisted file output: {line}"));
                    }
                    Stage::Live | Stage::Shutdown
                        if self.mode.writable()
                            && line.starts_with('[')
                            && line.ends_with("] unmounting done") =>
                    {
                        self.stage = Stage::Unmounted
                    }
                    Stage::Unmounted if line.ends_with("] rebooting...") => {
                        self.stage = Stage::Rebooting
                    }
                    Stage::Unmounted if line.ends_with("] power off...") => {
                        self.stage = Stage::PowerOff
                    }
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
            if self.live() {
                // Only the kernel's final lines matter after handing the
                // prompt to the user. A shell can print arbitrary binary data.
                if self.line.len() < 256 {
                    self.line.push(byte);
                }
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
                console.enqueue(if self.mode.writable() {
                    b"/rescue/sh\r"
                } else {
                    b"\r"
                })?;
                self.stage = Stage::Shell;
            } else if self.line == b"# " {
                match self.stage {
                    Stage::Shell if self.mode.writable() => {
                        console.enqueue(MOUNT)?;
                        self.stage = Stage::Mount;
                    }
                    Stage::Ready if self.mode == Mode::Shell => self.stage = Stage::Live,
                    Stage::Mount | Stage::Tmpfs => {
                        return Err("failed to mount writable NetBSD root and tmpfs".into());
                    }
                    Stage::Shell if self.mode == Mode::Bench => {
                        console.enqueue(WORKLOAD)?;
                        self.stage = Stage::Workload(0);
                    }
                    Stage::Workload(0) => {
                        return Err("missing NetBSD memory workload, rebuild the disk with netbsd/build.ps1".into());
                    }
                    Stage::Shell | Stage::Ready => {
                        console.enqueue(COMMAND)?;
                        self.stage = Stage::Parent;
                    }
                    Stage::Prompt if self.mode == Mode::Smoke => {
                        console.enqueue(if self.second { READ } else { SAVE })?;
                        self.stage = Stage::File;
                    }
                    Stage::Prompt | Stage::Reset => {
                        console.enqueue(if self.mode == Mode::Smoke && !self.second {
                            REBOOT
                        } else {
                            HALT
                        })?;
                        self.stage = Stage::Shutdown;
                    }
                    _ => return Err(format!("unexpected prompt at {:?}", self.stage)),
                }
            }
        }
        Ok(())
    }

    fn reset(&self, event: Event) -> Result<Event, String> {
        if self.mode.writable() {
            let expected = match self.stage {
                Stage::Rebooting => Event::Reboot,
                Stage::PowerOff => Event::Shutdown,
                _ => {
                    return Err(format!(
                        "{event:?} without clean NetBSD unmount at {:?}",
                        self.stage
                    ));
                }
            };
            let planned = if self.second {
                Event::Shutdown
            } else {
                Event::Reboot
            };
            if expected != event || (self.mode == Mode::Smoke && event != planned) {
                return Err(format!("unexpected {event:?} at {:?}", self.stage));
            }
        } else if event != Event::Shutdown {
            return Err(format!("unexpected {event:?} at {:?}", self.stage));
        } else if self.mode != Mode::Disposable {
            self.finish()?;
        }
        Ok(event)
    }

    fn finish(&self) -> Result<(), String> {
        if self.stage == Stage::PowerOff
            || (self.mode == Mode::RescueCheck && self.stage == Stage::Shutdown)
        {
            Ok(())
        } else {
            Err(format!("early shutdown at {:?}", self.stage))
        }
    }
}

struct Options<'a> {
    kernel: &'a str,
    disk: PathBuf,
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
        let mut disposable = false;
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
                ["--disposable", rest @ ..] if !disposable => {
                    disposable = true;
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
        let mode = match (mode, disposable) {
            (Mode::Shell, true) => Mode::Disposable,
            (Mode::Smoke, true) => Mode::RescueCheck,
            (Mode::Bench, true) => return Err("--disposable requires --shell or --smoke".into()),
            _ => mode,
        };
        let kernel = kernel.ok_or("netbsd requires a kernel")?;
        Ok(Self {
            kernel,
            disk: disk
                .map(PathBuf::from)
                .unwrap_or_else(|| Path::new(kernel).with_file_name("rootfs.img")),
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
) -> Result<Event, String> {
    let mut terminal = session
        .mode
        .interactive()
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
        if let Some(input) = &mut terminal
            && poll.elapsed() >= Duration::from_millis(5)
        {
            if session.live() {
                input.poll(&mut board.console, false)?;
            } else {
                // Accept host cancellation during setup, without interleaving
                // user keystrokes with the commands that prepare the root.
                input.poll(&mut Console::default(), false)?;
            }
            poll = Instant::now();
        }
        if !session.live() && start.elapsed() >= Duration::from_secs(300) {
            return Err(format!("300 second timeout at {:?}", session.stage));
        }
        match board.next_event()?.ok_or("unexpected timer stop")? {
            Event::Console => {
                let out = &board.console.output;
                bytes += out.len();
                if !session.live() && bytes > OUTPUT_LIMIT {
                    return Err("console exceeded 16 MiB".into());
                }
                log.write_all(out).map_err(|e| e.to_string())?;
                if session.mode != Mode::Bench {
                    stdout
                        .write_all(out)
                        .and_then(|_| stdout.flush())
                        .map_err(|e| e.to_string())?;
                }
                if session.mode != Mode::Disposable {
                    let before = session.stage;
                    session.observe(&mut board.console)?;
                    if session.mode == Mode::Bench && session.stage != before {
                        meter.observe(board, session.stage)?;
                    }
                }
            }
            Event::TimerSet(_) | Event::TimerEnabled => {}
            Event::Budget => board.machine.ctx().exec.left = BLOCK_LIMIT,
            reset @ (Event::Shutdown | Event::Reboot) => return session.reset(reset),
            event => return Err(format!("unexpected {event:?} at {:?}", session.stage)),
        }
    }
}

pub fn run(args: &[&str]) -> Result<(), String> {
    let opts = Options::parse(args)?;
    let kernel = fs::read(opts.kernel).map_err(|e| format!("{}: {e}", opts.kernel))?;
    let boot = Boot::prepare(&kernel, Some("root=dk0 -s"))?;
    let mut source = if opts.mode == Mode::Shell {
        let store = disk::Managed::acquire(Path::new(".misa/netbsd"), &opts.disk)?;
        eprintln!(
            "NetBSD saves .misa/netbsd/rootfs.img on clean reboot or poweroff. Ctrl+] discards this boot's changes."
        );
        disk::Source::Managed(store)
    } else {
        disk::Source::Seed(disk::seed(&opts.disk)?)
    };
    if opts.mode == Mode::Bench {
        return measure::run(&boot, &mut source, opts.quick, opts.compare_cache);
    }
    round(
        &boot,
        &mut source,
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
    source: &mut disk::Source,
    mode: Mode,
    trials: &[measure::Trial],
    root: &Path,
) -> Result<Vec<[measure::Sample; 2]>, String> {
    let mut first = [None, None];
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
        let mut file = source.working_copy()?;
        if mode.writable() {
            disk::validate(&images::snapshot(&mut file)?)?;
        }
        for number in 1usize.. {
            let dir = if number == 1 {
                dir.clone()
            } else {
                dir.join(format!("boot-{number}"))
            };
            let mut board = Board::with_disk(boot, backend, Some(file), cache)?;
            let mut session = Session {
                mode,
                second: number > 1,
                ..Default::default()
            };
            let mut meter = measure::Meter::default();
            let serial = dir.join("serial.log");
            let log = fs::create_dir_all(&dir)
                .and_then(|_| fs::File::create(&serial))
                .map_err(|e| format!("{}: {e}", dir.display()))?;
            // Keep interactive logs live. Benchmark transcripts fit in the buffer
            // and go to disk after both measurement intervals have ended.
            let mut log = io::BufWriter::with_capacity(
                if mode == Mode::Bench { OUTPUT_LIMIT } else { 0 },
                log,
            );
            let result = execute(&mut board, &mut session, &mut log, &mut meter);
            log.flush().map_err(|e| e.to_string())?;
            file = board.disk.take().unwrap();
            let disk = images::snapshot(&mut file)?;
            let result = result.and_then(|event| {
                let counts = board.devices.counts;
                if mode != Mode::Disposable
                    && (counts.errors != 0
                        || counts.reads == 0
                        || board.devices.rx_bytes == 0
                        || board.machine.ctx().sys.external_interrupts == 0)
                {
                    return Err("missing UART or disk activity, or failed block request".into());
                }
                if mode.writable() {
                    if counts.writes == 0 || counts.flushes == 0 {
                        return Err("missing NetBSD disk writes or flushes".into());
                    }
                    file.sync_all().map_err(|e| format!("flushing disk: {e}"))?;
                    if let disk::Source::Managed(disk_store) = source {
                        disk_store.commit(&disk)?;
                    } else {
                        disk::validate(&disk)?;
                    }
                }
                Ok(event)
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
                Ok(event) => format!("{event:?}"),
                Err(e) => format!("FAIL {e}"),
            };
            let pids = if matches!(mode, Mode::RescueCheck | Mode::Smoke) {
                format!(" shell={} child={}", session.parent, session.child)
            } else {
                String::new()
            };
            let summary = format!(
                "{name} {reason} pc={pc:#018x} ticks={} idle_ticks={} timer_interrupts={} external_interrupts={}{pids} rx_bytes={} reads={} errors={} cache={} writes={} disk_flushes={}",
                s.time,
                s.idle_ticks,
                s.timer_interrupts,
                s.external_interrupts,
                dev.rx_bytes,
                dev.counts.reads,
                dev.counts.errors,
                cache.name(),
                dev.counts.writes,
                dev.counts.flushes
            );
            let ram_crc = crc32fast::hash(m.vm.ram());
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
            let event = result.map_err(|e| format!("{name}: {e} (see {})", dir.display()))?;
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
                if let Some((ref previous, ref memory, ref image)) = first[number - 1] {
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
                    first[number - 1] = Some((state, ram.to_vec(), disk));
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
            if event == Event::Shutdown {
                break;
            }
        }
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_one_mode_and_one_live_backend() {
        let all =
            Options::parse(&["--backend", "all", "kernel", "--smoke", "--disk", "seed"]).unwrap();
        assert_eq!(all.backends, Backend::ALL);
        assert_eq!(all.mode, Mode::Smoke);
        assert_eq!(all.disk, Path::new("seed"));
        for (flag, mode) in [
            ("--shell", Mode::Disposable),
            ("--smoke", Mode::RescueCheck),
        ] {
            let opts = Options::parse(&["dir/kernel", flag, "--disposable"]).unwrap();
            assert_eq!(opts.mode, mode);
            assert_eq!(opts.disk, Path::new("dir/rootfs.img"));
        }
        assert_eq!(
            Options::parse(&["kernel", "--shell"]).unwrap().disk,
            Path::new("rootfs.img")
        );
        let live = Options::parse(&["kernel", "--disk", "seed", "--shell"]).unwrap();
        assert_eq!(live.mode, Mode::Shell);
        assert_eq!(live.backends, &[Backend::Shadow]);
        for args in [
            &["--disk", "seed", "--shell"][..],
            &["kernel", "--bench", "--disposable"],
            &["kernel", "--smoke", "--disposable", "--disposable"],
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

    const MOUNTED: &[u8] =
        b"\r\n/tmp/dk0 on / type ffs (local)\r\ntmpfs on /tmp type tmpfs (local)\r\n# ";
    const UNMOUNTED: &[u8] = b"\r\n[   1.0000000] unmounting done\r\n";
    const POWEROFF: &[u8] = b"[   1.0000000] power off...\r\n";
    const REBOOTING: &[u8] = b"[   1.0000000] rebooting...\r\n";

    fn feed(session: &mut Session, bytes: &[u8]) -> Result<Vec<u8>, String> {
        let mut console = Console::default();
        for &b in bytes {
            console.output = vec![b];
            session.observe(&mut console)?;
        }
        Ok(console.input.into())
    }

    #[test]
    fn writable_shell_requires_two_mounts_and_clean_reset() {
        let mut s = Session {
            mode: Mode::Shell,
            ..Default::default()
        };
        assert_eq!(
            feed(&mut s, BOOT).unwrap(),
            [b"/rescue/sh\r".as_slice(), MOUNT].concat()
        );
        assert!(!s.live());
        assert!(feed(&mut s, MOUNTED).unwrap().is_empty());
        assert!(s.live());
        assert!(
            feed(&mut s, b"cat log\r\npanic: recorded\r\n# ")
                .unwrap()
                .is_empty()
        );
        feed(&mut s, POWEROFF).unwrap();
        assert!(s.reset(Event::Shutdown).is_err());
        feed(&mut s, UNMOUNTED).unwrap();
        assert!(s.reset(Event::Reboot).is_err());
        feed(&mut s, REBOOTING).unwrap();
        assert!(s.reset(Event::Shutdown).is_err());
        assert_eq!(s.reset(Event::Reboot), Ok(Event::Reboot));
    }

    #[test]
    fn reject_missing_mount_and_failed_persistence_commands() {
        for bad in [
            b"\nmount_ffs: failed\n# ".as_slice(),
            b"\n/tmp/dk0 on / type ffs (read-only, local)\ntmpfs on /tmp type tmpfs (local)\n# ",
            b"\n/tmp/dk0 on / type ffs (local)\n# ",
        ] {
            let mut s = Session {
                mode: Mode::Shell,
                ..Default::default()
            };
            feed(&mut s, BOOT).unwrap();
            assert!(feed(&mut s, bad).is_err());
            assert!(!s.live());
        }
        for bad in [
            b"echo 'MISA read' && echo 'MISA verified'\n# ".as_slice(),
            b"\nMISA read\nwrong\nMISA verified\n# ",
            b"\nMISA read\nMisa NetBSD 0105\nextra\nMISA verified\n# ",
            b"\nMISA read\nMisa NetBSD 0105\n# ",
        ] {
            let mut s = Session {
                mode: Mode::Smoke,
                second: true,
                stage: Stage::File,
                ..Default::default()
            };
            assert!(feed(&mut s, bad).is_err());
        }
    }

    #[test]
    fn smoke_requires_reboot_then_exact_readback_and_poweroff() {
        for second in [false, true] {
            let mut s = Session {
                mode: Mode::Smoke,
                second,
                ..Default::default()
            };
            feed(&mut s, BOOT).unwrap();
            assert_eq!(feed(&mut s, MOUNTED).unwrap(), COMMAND);
            assert_eq!(
                feed(&mut s, b"\nshell=100\nchild=105\nchild-ok\n# ").unwrap(),
                if second { READ } else { SAVE }
            );
            let output = if second {
                b"\nMISA read\nMisa NetBSD 0105\nMISA verified\n# ".as_slice()
            } else {
                b"\nMISA saved\n# "
            };
            assert_eq!(
                feed(&mut s, output).unwrap(),
                if second { HALT } else { REBOOT }
            );
            assert!(s.reset(Event::Reboot).is_err());
            feed(&mut s, UNMOUNTED).unwrap();
            let (event, marker) = if second {
                (Event::Shutdown, POWEROFF)
            } else {
                (Event::Reboot, REBOOTING)
            };
            feed(&mut s, marker).unwrap();
            assert_eq!(s.reset(event), Ok(event));
            s.second = !second;
            assert!(s.reset(event).is_err());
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
