//! Drive the same interactive ash prompt used by a human. Treat the serial
//! stream as bytes: DBCN may split any line or combine several in one write.
use super::{Cpu, Mode, TIMEBASE, sbi::Console};

const PROMPT: &[u8] = b"misa# ";
const CHILD: &[u8] = b"echo shell=$$ && /bin/sh -c 'echo child=$$' && echo child-ok\r";
const HASH: &[u8] = b"printf abc >/tmp/misa-test && sha256sum /tmp/misa-test && echo hash-ok\r";
const SLEEP: &[u8] = b"echo sleeping && sleep 1 && echo awake\r";
const DIGEST: &str =
    "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  /tmp/misa-test";

#[derive(Debug, Default, PartialEq, Eq)]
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

#[derive(Default)]
pub struct Session {
    pub stage: Stage,
    pub disk: bool,
    pub second: bool,
    pub token: String,
    pub file_hash: Option<String>,
    pub benchmark_step: usize,
    root: bool,
    pub shell: Option<u32>,
    pub child: Option<u32>,
    pub sleep_ticks: u64,
    pub sleep_irqs: u64,
    line: Vec<u8>,
    hvc: bool,
    passed: bool,
    digest: bool,
    sleeping: Option<(u64, u64)>,
}

impl Session {
    pub fn observe(&mut self, mode: Mode, console: &mut Console, cpu: &Cpu) -> Result<(), String> {
        for i in 0..console.output.len() {
            let byte = console.output[i];
            if byte == b'\n' {
                let mut line = std::mem::take(&mut self.line);
                self.response(&String::from_utf8_lossy(&line), cpu)?;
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

    fn response(&mut self, line: &str, cpu: &Cpu) -> Result<(), String> {
        if line.contains("Kernel panic - not syncing:") {
            return Err("Linux kernel panic".into());
        }
        match self.stage {
            Stage::Boot => {
                self.hvc |= line.contains("console [hvc0] enabled");
                self.root |= line == "MISA root vda ext2 rw";
                if line == "MISA init pid=1" {
                    if self.root != self.disk {
                        return Err("unexpected Linux root filesystem".into());
                    }
                    if !self.hvc {
                        return Err("init started without hvc0 console".into());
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
                }
            }
            Stage::Sleep if line == "sleeping" => {
                self.sleeping = Some((cpu.time, cpu.timer_interrupts));
            }
            Stage::Sleep if line == "awake" => {
                if let Some((start, irqs)) = self.sleeping.take() {
                    self.sleep_ticks = cpu.time.wrapping_sub(start);
                    self.sleep_irqs = cpu.timer_interrupts - irqs;
                    self.passed = self.sleep_ticks >= TIMEBASE.into() && self.sleep_irqs > 0;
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
            s.observe(mode, &mut console, cpu)?;
        }
        Ok(())
    }

    #[test]
    fn scripted_session_requires_ordered_responses_and_shutdown() {
        let mut s = Session::default();
        let mut cpu = Cpu::default();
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
                s.observe(Mode::Smoke, &mut console, &cpu).unwrap();
            }
            // Observe queued commands over the actual guest read interface.
            let mut ram = [0; 128];
            cpu.x[17] = super::super::sbi::DBCN;
            cpu.x[16] = 1;
            cpu.x[10..12].copy_from_slice(&[128, 0]);
            super::super::sbi::call(&mut cpu, &mut ram, &mut console);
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
    fn interactive_prompt_accepts_arbitrary_commands() {
        let mut s = Session::default();
        send(&mut s, Mode::Shell, START, &Cpu::default()).unwrap();
        send(&mut s, Mode::Shell, "ls\nbin etc\nmisa# ", &Cpu::default()).unwrap();
        assert_eq!(s.stage, Stage::Interactive);
        s.shutdown().unwrap();
    }
}
