//! Host side of SBI v2.0 for the RV32 board.
use super::Event;
use crate::abi::Cpu;
pub use crate::devices::Console;

const BASE: u32 = 0x10;
pub const TIME: u32 = 0x5449_4d45;
pub const DBCN: u32 = 0x4442_434e;
pub const SRST: u32 = 0x5352_5354;
const NOT_SUPPORTED: i32 = -2;
const INVALID_PARAM: i32 = -3;
const IMPLEMENTATION_VERSION: u32 = {
    let (Ok(major), Ok(minor), Ok(patch)) = (
        u16::from_str_radix(env!("CARGO_PKG_VERSION_MAJOR"), 10),
        u8::from_str_radix(env!("CARGO_PKG_VERSION_MINOR"), 10),
        u8::from_str_radix(env!("CARGO_PKG_VERSION_PATCH"), 10),
    ) else {
        panic!("Misa version exceeds SBI implementation version fields")
    };
    (major as u32) << 16 | (minor as u32) << 8 | patch as u32
};

#[cfg(test)]
pub fn call(cpu: &mut Cpu, ram: &mut [u8], console: &mut Console) -> Option<Event> {
    call_tracking(cpu, ram, console, |_| {})
}

pub fn call_tracking(
    cpu: &mut Cpu,
    ram: &mut [u8],
    console: &mut Console,
    mark: impl FnOnce(std::ops::Range<usize>),
) -> Option<Event> {
    let mut event = None;
    console.output.clear();
    let [a0, a1, a2, _, _, _, fid, eid] = cpu.x[10..18].try_into().unwrap();
    let supported = |id| cpu.config.has_sbi() && matches!(id, BASE | TIME | DBCN | SRST);
    let (error, value) = match (eid, fid) {
        _ if !supported(eid) => (NOT_SUPPORTED, 0),
        (BASE, 0) => (0, 2 << 24),
        (BASE, 1) => (0, 0x4d49_5341), // private implementation ID
        (BASE, 2) => (0, IMPLEMENTATION_VERSION),
        (BASE, 3) => (0, u32::from(supported(a0))),
        (BASE, 4..=6) => (0, 0),
        (TIME, 0) => {
            cpu.deadline = (a1 as u64) << 32 | a0 as u64;
            event = Some(Event::TimerSet(cpu.deadline));
            (0, 0)
        }
        (DBCN, 0 | 1) => {
            let start = a1 as usize;
            if a2 != 0 || start > ram.len() || a0 as usize > ram.len() - start {
                (INVALID_PARAM, 0)
            } else if fid == 1 {
                let count = console.input.len().min(a0 as usize);
                mark(start..start + count);
                for (dst, byte) in ram[start..].iter_mut().zip(console.input.drain(..count)) {
                    *dst = byte;
                }
                (0, count as u32)
            } else {
                // Bound each exit. The guest can retry partial writes.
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
            (0, 0) => return Some(Event::Shutdown),
            (1 | 2, 0) => return Some(Event::Reboot),
            (0..=2, 1) => return Some(Event::SystemFailure),
            _ => (INVALID_PARAM, 0),
        },
        _ => (NOT_SUPPORTED, 0),
    };
    cpu.x[10] = error as u32;
    cpu.x[11] = value;
    if !console.output.is_empty() {
        event = Some(Event::Console);
    }
    event
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cpu() -> Cpu {
        Cpu {
            config: crate::abi::Rv32Config::sbi(128 << 20, false),
            ..Cpu::default()
        }
    }

    #[test]
    fn bare_machine_cannot_use_sbi_services() {
        let mut c = Cpu::default();
        for id in [BASE, TIME, DBCN, SRST] {
            c.x[17] = id;
            assert_eq!(call(&mut c, &mut [], &mut Console::default()), None);
            assert_eq!(c.x[10] as i32, NOT_SUPPORTED);
        }
    }

    fn invoke(eid: u32, fid: u32, args: [u32; 3]) -> (i32, u32, Vec<u8>) {
        let mut c = cpu();
        c.x[10..13].copy_from_slice(&args);
        c.x[16] = fid;
        c.x[17] = eid;
        let mut console = Console::default();
        let mut ram = *b"serial";
        let event = call(&mut c, &mut ram, &mut console);
        assert_eq!(
            event,
            (!console.output.is_empty()).then_some(Event::Console)
        );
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
    fn host_input_marks_only_consumed_bytes() {
        let mut c = cpu();
        c.x[17] = DBCN;
        c.x[16] = 1;
        let mut console = Console::default();
        console.enqueue(b"ab").unwrap();
        let mut ram = [0; 8192];
        c.x[10..12].copy_from_slice(&[128, 4095]);
        let mut written = None;
        call_tracking(&mut c, &mut ram, &mut console, |r| written = Some(r));
        assert_eq!(written, Some(4095..4097));
        assert_eq!(&ram[4095..4097], b"ab");
        c.x[10..12].copy_from_slice(&[128, 8191]);
        call_tracking(&mut c, &mut ram, &mut console, |_| {
            panic!("invalid read marked RAM")
        });
    }

    #[test]
    fn input_is_bounded_and_consumed_only_by_valid_reads() {
        let mut console = Console::default();
        console.enqueue(b"abcdef").unwrap();
        assert!(console.enqueue(&[0; 4091]).is_err());
        let mut c = cpu();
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
            assert_eq!(call(&mut c, &mut ram, &mut console), None);
            assert_eq!(&c.x[10..12], &[error as u32, n]);
        }
        assert_eq!(&ram, b"\0abcdef\0");
    }

    #[test]
    fn reset_distinguishes_shutdown_reboot_and_failure() {
        let mut c = cpu();
        c.x[17] = SRST;
        for (reason, action) in [(0, Some(Event::Shutdown)), (1, Some(Event::SystemFailure))] {
            c.x[11] = reason;
            assert_eq!(call(&mut c, &mut [], &mut Console::default()), action);
        }
        for kind in [1, 2] {
            c.x[10] = kind;
            c.x[11] = 0;
            assert_eq!(
                call(&mut c, &mut [], &mut Console::default()),
                Some(Event::Reboot)
            );
            c.x[11] = 1;
            assert_eq!(
                call(&mut c, &mut [], &mut Console::default()),
                Some(Event::SystemFailure)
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
            ..cpu()
        };
        c.x[17] = TIME;
        for (deadline, pending) in [(0x1_0000_0001u64, 0), (1 << 32, 32), (1, 32), (u64::MAX, 0)] {
            c.x[10] = deadline as u32;
            c.x[11] = (deadline >> 32) as u32;
            assert_eq!(
                call(&mut c, &mut [], &mut Console::default()),
                Some(Event::TimerSet(deadline))
            );
            assert_eq!((c.deadline, c.sip()), (deadline, pending));
            assert_eq!(&c.x[10..12], &[0, 0]);
        }
    }
}
