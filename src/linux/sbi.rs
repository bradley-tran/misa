//! Host side of SBI v2.0. Only supervisor ECALLs from the Linux profile arrive here.
use crate::abi::Cpu;
use std::collections::VecDeque;

const BASE: u32 = 0x10;
pub const TIME: u32 = 0x5449_4d45;
pub const DBCN: u32 = 0x4442_434e;
pub const SRST: u32 = 0x5352_5354;
const NOT_SUPPORTED: i32 = -2;
const INVALID_PARAM: i32 = -3;

#[derive(Default)]
pub struct Console {
    input: VecDeque<u8>,
    pub output: Vec<u8>,
}

impl Console {
    pub fn enqueue(&mut self, bytes: &[u8]) -> Result<(), String> {
        if bytes.len() > 4096 - self.input.len() {
            return Err("console input queue full".into());
        }
        self.input.extend(bytes);
        Ok(())
    }
}

#[derive(Debug, PartialEq)]
pub enum Action {
    Resume,
    Shutdown,
    Reboot,
    SystemFailure,
}

pub fn call(cpu: &mut Cpu, ram: &mut [u8], console: &mut Console) -> Action {
    console.output.clear();
    let [a0, a1, a2, _, _, _, fid, eid] = cpu.x[10..18].try_into().unwrap();
    let (error, value) = match (eid, fid) {
        (BASE, 0) => (0, 2 << 24),
        (BASE, 1) => (0, 0x4d49_5341), // private implementation ID
        (BASE, 2) => (0, 0x0000_0501),
        (BASE, 3) => (0, u32::from(matches!(a0, BASE | TIME | DBCN | SRST))),
        (BASE, 4..=6) => (0, 0),
        (TIME, 0) => {
            cpu.deadline = (a1 as u64) << 32 | a0 as u64;
            (0, 0)
        }
        (DBCN, 0 | 1) => {
            let start = a1 as usize;
            if a2 != 0 || start > ram.len() || a0 as usize > ram.len() - start {
                (INVALID_PARAM, 0)
            } else if fid == 1 {
                let count = console.input.len().min(a0 as usize);
                for (dst, byte) in ram[start..].iter_mut().zip(console.input.drain(..count)) {
                    *dst = byte;
                }
                (0, count as u32)
            } else {
                // Bound each exit. Linux retries partial writes.
                let count = a0.min(4096);
                console
                    .output
                    .extend_from_slice(&ram[start..start + count as usize]);
                (0, count)
            }
        }
        (DBCN, 2) => {
            console.output.push(a0 as u8);
            (0, 0)
        }
        (SRST, 0) => match (a0, a1) {
            (0, 0) => return Action::Shutdown,
            (1 | 2, 0) => return Action::Reboot,
            (0..=2, 1) => return Action::SystemFailure,
            _ => (INVALID_PARAM, 0),
        },
        _ => (NOT_SUPPORTED, 0),
    };
    cpu.x[10] = error as u32;
    cpu.x[11] = value;
    Action::Resume
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invoke(eid: u32, fid: u32, args: [u32; 3]) -> (i32, u32, Vec<u8>) {
        let mut c = Cpu::default();
        c.x[10..13].copy_from_slice(&args);
        c.x[16] = fid;
        c.x[17] = eid;
        let mut console = Console::default();
        let mut ram = *b"serial";
        assert_eq!(call(&mut c, &mut ram, &mut console), Action::Resume);
        assert_eq!((c.x[12], c.x[16], c.x[17]), (args[2], fid, eid));
        (c.x[10] as i32, c.x[11], console.output)
    }

    #[test]
    fn base_probes_and_unsupported_functions() {
        for fid in 0..=6 {
            assert_eq!(invoke(BASE, fid, [0; 3]).0, 0);
        }
        assert_eq!(invoke(BASE, 0, [0; 3]).1, 2 << 24);
        let version = invoke(BASE, 2, [0; 3]).1;
        assert_eq!(
            format!("{}.{}.{}", version >> 16, version >> 8 & 255, version & 255),
            env!("CARGO_PKG_VERSION")
        );
        for eid in [BASE, TIME, DBCN, SRST, 0x48534d] {
            assert_eq!(invoke(BASE, 3, [eid, 0, 0]).1, u32::from(eid != 0x48534d));
        }
        for eid in [BASE, TIME, DBCN, SRST, 99] {
            assert_eq!(invoke(eid, 9, [0; 3]).0, NOT_SUPPORTED);
        }
    }

    #[test]
    fn input_is_bounded_and_consumed_only_by_valid_reads() {
        let mut console = Console::default();
        console.enqueue(b"abcdef").unwrap();
        assert!(console.enqueue(&[0; 4091]).is_err());
        let mut c = Cpu::default();
        c.x[17] = DBCN;
        c.x[16] = 1;
        let mut ram = [0; 8];
        for (size, offset, error, n) in [
            (9, 0, INVALID_PARAM, 0),
            (0, 8, 0, 0),
            (2, 1, 0, 2),
            (5, 3, 0, 4),
            (8, 0, 0, 0),
        ] {
            c.x[10..12].copy_from_slice(&[size, offset]);
            assert_eq!(call(&mut c, &mut ram, &mut console), Action::Resume);
            assert_eq!(&c.x[10..12], &[error as u32, n]);
        }
        assert_eq!(&ram, b"\0abcdef\0");
    }

    #[test]
    fn reset_distinguishes_shutdown_reboot_and_failure() {
        let mut c = Cpu::default();
        c.x[17] = SRST;
        for (reason, action) in [(0, Action::Shutdown), (1, Action::SystemFailure)] {
            c.x[11] = reason;
            assert_eq!(call(&mut c, &mut [], &mut Console::default()), action);
        }
        for kind in [1, 2] {
            c.x[10] = kind;
            c.x[11] = 0;
            assert_eq!(
                call(&mut c, &mut [], &mut Console::default()),
                Action::Reboot
            );
            c.x[11] = 1;
            assert_eq!(
                call(&mut c, &mut [], &mut Console::default()),
                Action::SystemFailure
            );
        }
        for args in [[0, 2, 0], [3, 0, 0]] {
            assert_eq!(invoke(SRST, 0, args).0, INVALID_PARAM);
        }
    }

    #[test]
    fn debug_console_uses_checked_physical_buffers() {
        assert_eq!(invoke(DBCN, 0, [3, 3, 0]), (0, 3, b"ial".to_vec()));
        assert_eq!(invoke(DBCN, 1, [6, 0, 0]), (0, 0, vec![]));
        assert_eq!(invoke(DBCN, 2, [0xabcd, 0, 0]), (0, 0, vec![0xcd]));
        for args in [
            [7, 0, 0],
            [1, 6, 0],
            [1, 0, 1],
            [1, u32::MAX, 0],
            [u32::MAX, 1, 0],
        ] {
            for fid in 0..=1 {
                assert_eq!(invoke(DBCN, fid, args), (INVALID_PARAM, 0, vec![]));
            }
        }
    }

    #[test]
    fn rv32_timer_uses_both_halves_and_clears_pending() {
        let mut c = Cpu {
            time: 1 << 32,
            ..Cpu::default()
        };
        c.x[17] = TIME;
        for (deadline, pending) in [(0x1_0000_0001u64, 0), (1 << 32, 32), (1, 32), (u64::MAX, 0)] {
            c.x[10] = deadline as u32;
            c.x[11] = (deadline >> 32) as u32;
            assert_eq!(
                call(&mut c, &mut [], &mut Console::default()),
                Action::Resume
            );
            assert_eq!((c.deadline, c.sip()), (deadline, pending));
            assert_eq!(&c.x[10..12], &[0, 0]);
        }
    }
}
