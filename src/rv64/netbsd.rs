//! Single-user NetBSD sessions on the RV64 SBI board.
use super::board::{Boot, system::Board};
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

const COMMAND: &[u8] = b"echo shell=$$ && /bin/sh -c 'echo child=$$' && echo child-ok\r";
const HALT: &[u8] = b"/rescue/halt -pq\r";

#[derive(Debug, PartialEq, Default)]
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
    Prompt,
    Shutdown,
}

#[derive(Default)]
struct Session {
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
        if self.stage == Stage::Shutdown {
            Ok(())
        } else {
            Err(format!("early shutdown at {:?}", self.stage))
        }
    }
}

struct Options<'a> {
    kernel: &'a str,
    disk: &'a str,
    shell: bool,
    backends: &'static [Backend],
}

impl<'a> Options<'a> {
    fn parse(mut args: &[&'a str]) -> Result<Self, String> {
        let mut kernel = None;
        let mut disk = None;
        let mut shell = None;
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
                [mode @ ("--shell" | "--smoke"), rest @ ..] if shell.is_none() => {
                    shell = Some(*mode == "--shell");
                    args = rest
                }
                [file, rest @ ..] if kernel.is_none() && !file.starts_with("--") => {
                    kernel = Some(*file);
                    args = rest
                }
                _ => return Err(format!("invalid or repeated netbsd argument: {}", args[0])),
            }
        }
        let backends = selection.unwrap_or(&[Backend::Shadow]);
        let shell = shell.ok_or("netbsd requires --shell or --smoke")?;
        if shell && backends.len() != 1 {
            return Err("--shell requires a single backend".into());
        }
        Ok(Self {
            kernel: kernel.ok_or("netbsd requires a kernel")?,
            disk: disk.ok_or("netbsd requires --disk")?,
            shell,
            backends,
        })
    }
}

fn execute(
    board: &mut Board,
    shell: bool,
    session: &mut Session,
    log: &mut fs::File,
) -> Result<(), String> {
    let mut terminal = shell
        .then(|| Terminal::open("/rescue/halt -pq"))
        .transpose()?;
    let start = Instant::now();
    let mut poll = start;
    let mut stdout = io::stdout().lock();
    let mut bytes = 0usize;
    board.machine.ctx().exec.left = BLOCK_LIMIT;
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
                if !shell && bytes > 16 << 20 {
                    return Err("console exceeded 16 MiB".into());
                }
                log.write_all(out)
                    .and_then(|_| stdout.write_all(out))
                    .and_then(|_| stdout.flush())
                    .map_err(|e| e.to_string())?;
                if !shell {
                    session.observe(&mut board.console)?;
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
    let mut first = None;
    for &backend in opts.backends {
        let name = backend.name();
        let dir = Path::new("target/misa-netbsd").join(name);
        let mut file = disk::private().map_err(|e| e.to_string())?;
        seed.rewind().map_err(|e| e.to_string())?;
        if io::copy(&mut seed, &mut file).map_err(|e| e.to_string())? != DISK_BYTES {
            return Err("disk changed during copy".into());
        }
        let mut board = Board::with_disk(&boot, backend, Some(file))?;
        let mut session = Session::default();
        let serial = dir.join("serial.log");
        let mut log = fs::create_dir_all(&dir)
            .and_then(|_| fs::File::create(&serial))
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        let result = execute(&mut board, opts.shell, &mut session, &mut log).and_then(|()| {
            if !opts.shell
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
        let state = (pc, x, f, fcsr, reservation, s, mapped);
        let dev = board.devices;
        let reason = match &result {
            Ok(()) => "Shutdown".to_owned(),
            Err(e) => format!("FAIL {e}"),
        };
        let pids = if opts.shell {
            String::new()
        } else {
            format!(" shell={} child={}", session.parent, session.child)
        };
        let summary = format!(
            "{name} {reason} pc={pc:#018x} ticks={} idle_ticks={} timer_interrupts={} external_interrupts={}{pids} rx_bytes={} reads={} errors={}",
            s.time,
            s.idle_ticks,
            s.timer_interrupts,
            s.external_interrupts,
            dev.rx_bytes,
            dev.counts.reads,
            dev.counts.errors
        );
        let ram_crc = crc32fast::hash(m.vm.ram());
        let disk = disk::snapshot(board.disk.as_mut().unwrap())?;
        let disk_crc = crc32fast::hash(&disk);
        let status = format!(
            "{summary}\nram_crc32={ram_crc:08x} disk_crc32={disk_crc:08x}\ntranslations={} bytes={} flushes={} whp_returns={}\nsv39_fetch={mapped} system={s:#x?}\nx={x:#x?}\nf={f:#x?}\nfcsr={fcsr:#x} reservation={reservation:#x}\ndevices={dev:?}\n",
            m.translations, m.vm.code_bytes, m.vm.cache.flushes, m.returns
        );
        fs::write(dir.join("status.txt"), status).map_err(|e| e.to_string())?;
        println!("{summary}");
        result.map_err(|e| format!("{name}: {e} (see {})", dir.display()))?;
        if opts.backends.len() > 1 {
            let state = (
                state,
                dev,
                board.console.input,
                fs::read(serial).map_err(|e| e.to_string())?,
            );
            let ram = m.vm.ram();
            if let Some((ref previous, ref memory, ref image)) = first {
                if &state != previous {
                    return Err(format!("{name}: CPU, device or console mismatch"));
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
    }
    Ok(())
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
        assert!(live.shell);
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
