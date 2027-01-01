//! Host-side SBI v2.0. Adapters widen arguments and assemble the absolute
//! TIME deadline before entering the common service implementation.
use crate::devices::Console;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Event {
    Console,
    TimerSet(u64),
    TimerEnabled,
    Budget,
    Shutdown,
    Reboot,
    SystemFailure,
}

pub const BASE: u32 = 0x10;
pub const TIME: u32 = 0x5449_4d45;
pub const DBCN: u32 = 0x4442_434e;
pub const SRST: u32 = 0x5352_5354;
pub const NOT_SUPPORTED: i32 = -2;
pub const INVALID_PARAM: i32 = -3;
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

pub fn call(
    args: &mut [u64; 8],
    base: u64,
    ram: &mut [u8],
    console: &mut Console,
    mark: impl FnOnce(std::ops::Range<usize>),
) -> Option<Event> {
    console.output.clear();
    let [a0, a1, a2, _, _, _, fid, eid] = *args;
    let supported = |id| matches!(u32::try_from(id), Ok(BASE | TIME | DBCN | SRST));
    let mut event = None;
    let (error, value) = match (u32::try_from(eid), fid) {
        (Ok(BASE), 0) => (0, 2 << 24),
        (Ok(BASE), 1) => (0, 0x4d49_5341), // private implementation ID
        (Ok(BASE), 2) => (0, u64::from(IMPLEMENTATION_VERSION)),
        (Ok(BASE), 3) => (0, u64::from(supported(a0))),
        (Ok(BASE), 4..=6) => (0, 0),
        (Ok(TIME), 0) => {
            event = Some(Event::TimerSet(a0));
            (0, 0)
        }
        (Ok(DBCN), 0 | 1) => {
            let offset = a1.wrapping_sub(base);
            let len = ram.len() as u64;
            if a2 != 0 || offset > len || a0 > len - offset {
                (INVALID_PARAM, 0)
            } else {
                let start = offset as usize;
                if fid == 1 {
                    let count = console.input.len().min(a0 as usize);
                    mark(start..start + count);
                    for (dst, byte) in ram[start..].iter_mut().zip(console.input.drain(..count)) {
                        *dst = byte;
                    }
                    (0, count as u64)
                } else {
                    // Bound each exit. The guest can retry partial writes.
                    let count = a0.min(4096);
                    console
                        .output
                        .extend_from_slice(&ram[start..start + count as usize]);
                    (0, count)
                }
            }
        }
        (Ok(DBCN), 2) => {
            console.output.push(a0 as u8);
            (0, 0)
        }
        (Ok(SRST), 0) => match (a0, a1) {
            (0, 0) => return Some(Event::Shutdown),
            (1 | 2, 0) => return Some(Event::Reboot),
            (0..=2, 1) => return Some(Event::SystemFailure),
            _ => (INVALID_PARAM, 0),
        },
        _ => (NOT_SUPPORTED, 0),
    };
    args[0] = error as u64;
    args[1] = value;
    if !console.output.is_empty() {
        event = Some(Event::Console);
    }
    event
}
