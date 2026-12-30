//! Drive the same interactive ash prompt used by a human. Treat the serial
//! stream as bytes: either transport may split lines or combine writes.
use super::{Cpu, Mode, TIMEBASE};
use crate::devices::Console;

#[derive(Clone, Copy)]
pub struct Sample {
    pub console: &'static str,
    pub timebase: u32,
    pub ticks: u64,
    pub timer_irqs: u64,
}

impl From<&Cpu> for Sample {
    fn from(cpu: &Cpu) -> Self {
        Self {
            console: "hvc0",
            timebase: TIMEBASE,
            ticks: cpu.time,
            timer_irqs: cpu.timer_interrupts,
        }
    }
}

const PROMPT: &[u8] = b"misa# ";
const CHILD: &[u8] = b"echo shell=$$ && /bin/sh -c 'echo child=$$' && echo child-ok\r";
const HASH: &[u8] = b"printf abc >/tmp/misa-test && sha256sum /tmp/misa-test && echo hash-ok\r";
const SLEEP: &[u8] = b"echo sleeping && sleep 1 && echo awake\r";
const DIGEST: &str =
    "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  /tmp/misa-test";

#[derive(Debug, Default, Clone, PartialEq, Eq)]
#[cfg_attr(misa_host, derive(serde::Serialize, serde::Deserialize))]
pub enum Stage {
    #[default]
    Boot,
    Prompt,
    Interactive,
    Child,
    Checksum,
    Sleep,
    Persist,
    Verify,
    Workload,
    Reboot,
    Poweroff,
    Shutdown,
}

#[derive(Default, Clone, PartialEq, Eq)]
#[cfg_attr(misa_host, derive(serde::Serialize, serde::Deserialize))]
pub struct Session {
    pub stage: Stage,
    pub disk: bool,
    pub second: bool,
    token: String,
    file_hash: Option<String>,
    pub clean: bool,
    pub benchmark_step: usize,
    file_only: bool,
    root: bool,
    pub shell: Option<u32>,
    pub child: Option<u32>,
    pub sleep_ticks: u64,
    pub sleep_irqs: u64,
    line: Vec<u8>,
    enabled: bool,
    passed: bool,
    digest: bool,
    sleeping: Option<(u64, u64)>,
}

impl Session {
    #[cfg(misa_host)]
    pub fn checkpoint(arm: bool, second: bool) -> Self {
        Self {
            disk: true,
            file_only: arm,
            second,
            ..Self::default()
        }
    }

    #[cfg(misa_host)]
    pub fn valid_checkpoint(&self) -> bool {
        self.disk
            && self.line.len() <= 4096
            && !self.clean
            && !self.second
            && self.token.is_empty()
            && self.file_hash.is_none()
    }

    pub fn file_benchmark() -> Self {
        Self {
            file_only: true,
            ..Self::first(true)
        }
    }

    pub fn first(disk: bool) -> Self {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        Self {
            disk,
            token: format!("{:x}-{:x}", std::process::id(), now.as_nanos()),
            ..Self::default()
        }
    }

    // Only the persistence check spans boots. Recheck the console, mount,
    // prompt and shutdown from scratch on the new machine.
    pub fn next(self, mode: Mode) -> Self {
        Self {
            disk: self.disk,
            second: mode != Mode::Shell,
            token: self.token,
            file_hash: self.file_hash,
            file_only: self.file_only,
            ..Self::default()
        }
    }

    pub fn observe(
        &mut self,
        mode: Mode,
        console: &mut Console,
        sample: Sample,
    ) -> Result<(), String> {
        for i in 0..console.output.len() {
            let byte = console.output[i];
            if byte == b'\n' {
                let mut line = std::mem::take(&mut self.line);
                self.response(&String::from_utf8_lossy(&line), sample)?;
                line.clear();
                self.line = line;
            } else if byte != b'\r' && self.line.len() < 4096 {
                self.line.push(byte);
                if self.line == PROMPT {
                    self.prompt(mode, console)?;
                }
            }
        }
        Ok(())
    }

    fn response(&mut self, line: &str, sample: Sample) -> Result<(), String> {
        if line.starts_with("Kernel panic - not syncing:") {
            return Err("Linux kernel panic".into());
        }
        // BusyBox reboot can return to ash before init runs the shutdown
        // hook. Its output then shares the last prompt's line.
        if matches!(
            self.stage,
            Stage::Interactive | Stage::Reboot | Stage::Poweroff
        ) && matches!(line, "MISA root clean" | "misa# MISA root clean")
        {
            self.clean = true;
        }
        match self.stage {
            Stage::Boot => {
                self.enabled |= line.contains(&format!("console [{}] enabled", sample.console));
                self.root |= line == "MISA root vda ext2 rw";
                if line == "MISA init pid=1" {
                    if self.root != self.disk {
                        return Err("unexpected Linux root filesystem".into());
                    }
                    if !self.enabled {
                        return Err(format!("init started without {} console", sample.console));
                    }
                    self.stage = Stage::Prompt;
                }
            }
            Stage::Child => {
                if let Some(pid) = line.strip_prefix("shell=") {
                    self.shell = pid.parse().ok().filter(|&n| n > 1);
                } else if let Some(pid) = line.strip_prefix("child=") {
                    self.child = pid.parse().ok().filter(|&n| n > 1);
                } else if line == "child-ok" {
                    self.passed =
                        self.shell.is_some() && self.child.is_some() && self.shell != self.child;
                }
            }
            Stage::Checksum => {
                self.digest |= line == DIGEST;
                self.passed |= line == "hash-ok" && self.digest;
            }
            Stage::Persist | Stage::Verify => {
                if let Some(hash) = line.strip_suffix("  /misa-persist")
                    && hash.len() == 64
                    && hash.bytes().all(|c| c.is_ascii_hexdigit())
                {
                    if self.second && self.file_hash.as_deref() != Some(hash) {
                        return Err("file digest changed across reboot".into());
                    }
                    self.file_hash = Some(hash.to_owned());
                    self.digest = true;
                }
                self.passed |= self.digest && line == "persist-ok";
            }
            Stage::Workload => {
                let lines: &[&str] = if self.second {
                    &["MISA read begin", "MISA read end", "MISA workload ok"]
                } else if self.file_only {
                    &["MISA write begin", "MISA write end", "MISA workload ok"]
                } else {
                    &[
                        "MISA memory begin",
                        "MISA memory end",
                        "MISA memory ba250d9a",
                        "MISA write begin",
                        "MISA write end",
                        "MISA workload ok",
                    ]
                };
                if lines.get(self.benchmark_step) == Some(&line) {
                    self.benchmark_step += 1;
                    self.passed = self.benchmark_step == lines.len();
                } else if self.file_only && line.starts_with("MISA ") {
                    return Err(format!("unexpected disk workload marker: {line}"));
                }
            }
            Stage::Sleep if line == "sleeping" => {
                self.sleeping = Some((sample.ticks, sample.timer_irqs));
            }
            Stage::Sleep if line == "awake" => {
                if let Some((start, irqs)) = self.sleeping.take() {
                    self.sleep_ticks = sample.ticks.wrapping_sub(start);
                    self.sleep_irqs = sample.timer_irqs.wrapping_sub(irqs);
                    self.passed = self.sleep_ticks >= sample.timebase.into() && self.sleep_irqs > 0;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn prompt(&mut self, mode: Mode, console: &mut Console) -> Result<(), String> {
        // A prompt is an acknowledgement only after the required complete
        // response lines. In particular, the command echo is never evidence.
        let (next, command) = match self.stage {
            Stage::Prompt if mode == Mode::Shell => {
                self.stage = Stage::Interactive;
                return Ok(());
            }
            Stage::Prompt if mode == Mode::Bench => (
                Stage::Workload,
                if self.second {
                    b"misa-workload read\r".as_slice()
                } else {
                    b"misa-workload write\r".as_slice()
                },
            ),
            Stage::Prompt if self.second => {
                self.stage = Stage::Verify;
                return console.enqueue(format!("[ ! -e /tmp/misa-test ] && [ \"$(cat /misa-persist)\" = {} ] && sha256sum /misa-persist && echo persist-ok\r", self.token).as_bytes());
            }
            Stage::Prompt => (Stage::Child, CHILD),
            Stage::Child if self.passed => (Stage::Checksum, HASH),
            Stage::Checksum if self.passed => (Stage::Sleep, SLEEP),
            Stage::Sleep if self.passed && self.disk => {
                self.stage = Stage::Persist;
                self.passed = false;
                self.digest = false;
                return console.enqueue(format!("printf {} >/misa-persist && sync && sha256sum /misa-persist && echo persist-ok\r", self.token).as_bytes());
            }
            Stage::Persist | Stage::Workload if self.passed && !self.second => {
                (Stage::Reboot, b"reboot\r".as_slice())
            }
            Stage::Sleep | Stage::Verify | Stage::Workload if self.passed => {
                (Stage::Poweroff, b"exec poweroff\r".as_slice())
            }
            // BusyBox reboot signals PID 1 and can return before shutdown starts.
            Stage::Interactive | Stage::Reboot => return Ok(()),
            _ => {
                return Err(format!(
                    "unexpected prompt or failed check at {:?}",
                    self.stage
                ));
            }
        };
        self.passed = false;
        self.stage = next;
        console.enqueue(command)
    }

    pub fn reboot(&self) -> Result<(), String> {
        if !matches!(self.stage, Stage::Interactive | Stage::Reboot) {
            return Err(format!("premature reboot at {:?}", self.stage));
        }
        Ok(())
    }

    pub fn shutdown(&mut self) -> Result<(), String> {
        if !matches!(self.stage, Stage::Interactive | Stage::Poweroff) {
            return Err(format!("premature shutdown at {:?}", self.stage));
        }
        self.stage = Stage::Shutdown;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &str = "printk: legacy console [hvc0] enabled\r\nMISA init pid=1\r\nmisa# ";
    const PIDS: &str = "echo shell=$$ && /bin/sh -c 'echo child=$$' && echo child-ok\r\nshell=13\r\nchild=14\r\nchild-ok\r\nmisa# ";

    fn send(s: &mut Session, mode: Mode, text: &str, cpu: &Cpu) -> Result<(), String> {
        let mut console = Console::default();
        for chunk in text.as_bytes().chunks(3) {
            console.output.clear();
            console.output.extend_from_slice(chunk);
            s.observe(mode, &mut console, cpu.into())?;
        }
        Ok(())
    }

    #[test]
    fn scripted_session_requires_ordered_responses_and_shutdown() {
        let mut s = Session::default();
        let mut cpu = Cpu {
            config: crate::abi::Rv32Config::sbi(128 << 20, false),
            ..Cpu::default()
        };
        let mut console = Console::default();
        for (response, command) in [
            (START.to_owned(), CHILD),
            (PIDS.to_owned(), HASH),
            (
                format!("sha256sum ...\r\n{DIGEST}\r\nhash-ok\r\nmisa# "),
                SLEEP,
            ),
            ("sleep ...\r\nsleeping\r\n".to_owned(), &[][..]),
            ("awake\r\nmisa# ".to_owned(), b"exec poweroff\r".as_slice()),
        ] {
            assert!(s.shutdown().is_err());
            for byte in response.bytes() {
                console.output = vec![byte];
                s.observe(Mode::Smoke, &mut console, (&cpu).into()).unwrap();
            }
            // Observe queued commands over the actual guest read interface.
            let mut ram = [0; 128];
            cpu.x[17] = crate::rv32::sbi::DBCN;
            cpu.x[16] = 1;
            cpu.x[10..12].copy_from_slice(&[128, 0]);
            crate::rv32::sbi::call(&mut cpu, &mut ram, &mut console);
            assert_eq!(&ram[..cpu.x[11] as usize], command);
            cpu.time += u64::from(TIMEBASE);
            cpu.timer_interrupts += 1;
        }
        s.shutdown().unwrap();
        assert_eq!(s.stage, Stage::Shutdown);
        assert_eq!((s.sleep_ticks, s.sleep_irqs), (10_000_000, 1));
    }

    #[test]
    fn echo_and_incomplete_results_never_pass() {
        let cpu = Cpu::default();
        for response in [
            "MISA init pid=1\n",
            "Kernel panic - not syncing: no init\n",
            &format!("{START}echo shell=$$ && echo child-ok\r\nmisa# "),
            &format!("{START}\nshell=3\nchild=3\nchild-ok\nmisa# "),
            &format!("{START}{PIDS}\nbad digest\nhash-ok\nmisa# "),
            &format!("{START}{PIDS}\n{DIGEST}\nhash-ok\nmisa# \nsleeping\nawake\nmisa# "),
        ] {
            assert!(send(&mut Session::default(), Mode::Smoke, response, &cpu).is_err());
        }
    }

    #[test]
    fn both_elapsed_time_and_interrupt_delivery_are_required() {
        for (time, irqs) in [(10_000_000, 0), (9_999_999, 1)] {
            let mut s = Session {
                stage: Stage::Sleep,
                ..Session::default()
            };
            let mut cpu = Cpu::default();
            send(&mut s, Mode::Smoke, "sleeping\n", &cpu).unwrap();
            cpu.time = time;
            cpu.timer_interrupts = irqs;
            assert!(send(&mut s, Mode::Smoke, "awake\nmisa# ", &cpu).is_err());
        }
    }

    #[test]
    fn disk_requires_mount_evidence_and_matching_hash_after_reboot() {
        let cpu = Cpu::default();
        let mut s = Session {
            disk: true,
            ..Session::default()
        };
        assert!(send(&mut s, Mode::Smoke, START, &cpu).is_err());
        let start = START.replace("MISA init", "MISA root vda ext2 rw\nMISA init");
        let verify = || Session {
            disk: true,
            second: true,
            token: "abc".into(),
            file_hash: Some(DIGEST[..64].into()),
            ..Session::default()
        };
        let mut s = verify();
        send(&mut s, Mode::Smoke, &start, &cpu).unwrap();
        assert_eq!(s.stage, Stage::Verify);
        assert!(
            send(
                &mut s,
                Mode::Smoke,
                "echo persist-ok\npersist-ok\nmisa# ",
                &cpu
            )
            .is_err()
        );
        let mut s = verify();
        assert!(
            send(
                &mut s,
                Mode::Smoke,
                &format!(
                    "{start}sha256sum /misa-persist\r\n{}  /misa-persist\n",
                    "0".repeat(64)
                ),
                &cpu
            )
            .is_err()
        );
        let mut s = verify();
        send(
            &mut s,
            Mode::Smoke,
            &format!(
                "{start}sha256sum /misa-persist\r\n{}  /misa-persist\npersist-ok\nmisa# ",
                &DIGEST[..64]
            ),
            &cpu,
        )
        .unwrap();
        s.shutdown().unwrap();
    }

    #[test]
    fn reboot_carries_the_file_check_but_requires_fresh_shutdown_evidence() {
        let cpu = Cpu::default();
        let mut first = Session::first(true);
        first.stage = Stage::Persist;
        let token = first.token.clone();
        let hash = &DIGEST[..64];
        send(
            &mut first,
            Mode::Smoke,
            &format!("{hash}  /misa-persist\npersist-ok\nmisa# reboot\r\n"),
            &cpu,
        )
        .unwrap();
        first.reboot().unwrap();
        assert!(first.shutdown().is_err());
        send(&mut first, Mode::Smoke, "echo MISA root clean\n", &cpu).unwrap();
        assert!(!first.clean);
        send(&mut first, Mode::Smoke, "misa# MISA root clean\r\n", &cpu).unwrap();
        assert!(first.clean);
        let mut second = first.next(Mode::Smoke);
        assert_eq!(second.stage, Stage::Boot);
        assert!(second.disk && second.second && !second.clean);
        assert_eq!(second.token, token);
        assert_eq!(second.file_hash.as_deref(), Some(hash));
        assert!(second.reboot().is_err());
        assert!(send(&mut second, Mode::Smoke, START, &cpu).is_err());
    }

    #[test]
    fn arm_console_and_sleep_use_the_arm_timebase() {
        let mut s = Session::default();
        let mut sample = Sample {
            console: "ttyAMA0",
            timebase: 1_000_000,
            ticks: 100,
            timer_irqs: 5,
        };
        let mut console = Console {
            output: START.as_bytes().to_vec(),
            ..Default::default()
        };
        assert!(s.observe(Mode::Smoke, &mut console, sample).is_err());
        let mut s = Session::default();
        for byte in START.replace("hvc0", "ttyAMA0").bytes() {
            console.output = vec![byte];
            s.observe(Mode::Smoke, &mut console, sample).unwrap();
        }
        assert_eq!(s.stage, Stage::Child);
        assert!(s.shutdown().is_err());
        s.stage = Stage::Sleep;
        s.response("sleeping", sample).unwrap();
        sample.ticks += 1_000_000;
        sample.timer_irqs += 1;
        s.response("awake", sample).unwrap();
        s.prompt(Mode::Smoke, &mut console).unwrap();
        assert_eq!(s.stage, Stage::Poweroff);
        s.shutdown().unwrap();
    }

    #[test]
    fn file_benchmark_requires_ordered_markers_and_verification_across_reboot() {
        let cpu = Cpu::default();
        let start = format!("MISA root vda ext2 rw\n{START}misa-workload write\n");
        let first = || {
            let mut s = Session::file_benchmark();
            send(&mut s, Mode::Bench, &start, &cpu).unwrap();
            assert_eq!(s.stage, Stage::Workload);
            s
        };
        for invalid in [
            "MISA memory begin\n",
            "MISA write end\n",
            "MISA write begin\nMISA write begin\n",
            "MISA write begin\nMISA write end\nmisa# ",
            "misa-workload: not found\nmisa# ",
        ] {
            assert!(send(&mut first(), Mode::Bench, invalid, &cpu).is_err());
        }
        let second = || {
            let mut s = first();
            send(&mut s, Mode::Bench,
                "MISA write begin\nMISA write end\nMISA workload ok\nmisa# reboot\nMISA root clean\n",
                &cpu).unwrap();
            s.reboot().unwrap();
            assert!(s.clean);
            let mut s = s.next(Mode::Bench);
            assert!(!s.clean && s.second && s.disk);
            send(&mut s, Mode::Bench, &start.replace("write", "read"), &cpu).unwrap();
            send(
                &mut s,
                Mode::Bench,
                "MISA read begin\nMISA read end\n",
                &cpu,
            )
            .unwrap();
            s
        };
        assert!(send(&mut second(), Mode::Bench, "misa# ", &cpu).is_err());
        let mut s = second();
        send(&mut s, Mode::Bench, "MISA workload ok\nmisa# ", &cpu).unwrap();
        s.shutdown().unwrap();
    }

    #[test]
    fn interactive_prompt_accepts_arbitrary_commands() {
        let mut s = Session::default();
        send(&mut s, Mode::Shell, START, &Cpu::default()).unwrap();
        send(&mut s, Mode::Shell, "ls\nbin etc\nmisa# ", &Cpu::default()).unwrap();
        assert_eq!(s.stage, Stage::Interactive);
        s.shutdown().unwrap();
    }
}
