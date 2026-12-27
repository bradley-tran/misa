//! ARM-state subset for the register experiment. Traces are immutable
//! instruction words, separate from the flat data RAM. This is not an ELF CPU.
mod measure;
mod reference;
#[cfg(test)]
mod tests;
mod traces;
pub use measure::run;

use crate::{
    abi::*,
    execution::{Code, Field, FlatVm, Plan, Scratch::*, Width},
};
use std::mem::offset_of;

const BASE: u32 = 0x8000_0000;
const STOP: u32 = 0xe120_0070; // BKPT #0

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct State {
    r: [u32; 15],
    n: u8,
    z: u8,
    c: u8,
    v: u8,
}

fn state(vm: &mut FlatVm) -> &mut State {
    // SAFETY: guest() starts after an 8-byte aligned prefix on a stopped
    // VP. State is entirely integers, with no invalid bit patterns.
    const {
        assert!(size_of::<State>() + size_of::<Execution>() <= 128);
    }
    unsafe { &mut *vm.guest().as_mut_ptr().cast() }
}

fn reg(index: usize) -> Field {
    assert!(index < 15);
    Field {
        offset: size_of::<Execution>() + offset_of!(State, r) + index * 4,
        width: Width::W32,
    }
}

const N: u8 = (size_of::<Execution>() + offset_of!(State, n)) as u8;
const Z: u8 = (size_of::<Execution>() + offset_of!(State, z)) as u8;
const C: u8 = (size_of::<Execution>() + offset_of!(State, c)) as u8;
const V: u8 = (size_of::<Execution>() + offset_of!(State, v)) as u8;

#[derive(Clone, Copy)]
struct Variant {
    name: &'static str,
    legacy: bool,
    pinned: usize,
}

const VARIANTS: [Variant; 5] = [
    Variant {
        name: "legacy",
        legacy: true,
        pinned: 0,
    },
    Variant {
        name: "memory",
        legacy: false,
        pinned: 0,
    },
    Variant {
        name: "fixed4",
        legacy: false,
        pinned: 4,
    },
    Variant {
        name: "fixed6",
        legacy: false,
        pinned: 6,
    },
    Variant {
        name: "fixed8",
        legacy: false,
        pinned: 8,
    },
];

impl Variant {
    fn plan(self) -> Plan {
        Plan::new(self.legacy, &(0..self.pinned).map(reg).collect::<Vec<_>>())
    }
}

// A false condition skips the whole instruction, including address
// checks, memory effects, writeback and updates to the four flag bytes.
fn predicate(code: &mut Code, cond: u32) -> Result<Option<usize>, String> {
    let flag = match cond {
        14 => return Ok(None),
        0 | 1 => Z,
        2 | 3 => C,
        _ => return Err(format!("unsupported condition {cond}")),
    };
    code.emit(&[0x41, 0x80, 0x7f, flag, 0]); // cmp byte [r15+flag],0
    Ok(Some(code.jcc(4 | cond as u8 & 1)))
}

fn translate(
    words: &[u32],
    plan: &Plan,
    backend: Backend,
    limit: usize,
) -> Result<Vec<(u64, Code)>, String> {
    assert!((1..=BLOCK_WORDS).contains(&limit));
    let mut blocks = Vec::new();
    let mut start = BASE;
    let mut code = Code::default();
    for (i, &word) in words.iter().enumerate() {
        let pc = BASE + 4 * i as u32;
        let next = pc + 4;
        let rn = (word >> 16 & 15) as usize;
        let rd = (word >> 12 & 15) as usize;
        let rm = (word & 15) as usize;
        let skip = predicate(&mut code, word >> 28)?;
        let mut end = false;
        match word & 0x0fff_ffff {
            _ if word == STOP => {
                plan.key32(&mut code, pc);
                code.stop(BREAK);
                end = true;
            }
            w if w >> 24 == 10 => {
                // B, ARM reads PC+8
                let delta = ((word << 8) as i32) >> 6;
                plan.key32(&mut code, (pc + 8).wrapping_add_signed(delta));
                code.dispatch();
                end = true;
            }
            w if matches!(w & 0x0ff0_0ff0, 0x0080_0000 | 0x0020_0000)
                && [rn, rd, rm].iter().all(|&r| r < 15) =>
            {
                plan.read(&mut code, Ax, reg(rn));
                plan.read(&mut code, Cx, reg(rm));
                code.emit(if w >> 20 == 8 {
                    &[0x01, 0xc8]
                } else {
                    &[0x31, 0xc8]
                }); // ADD / EOR
                plan.write(&mut code, reg(rd), Ax);
            }
            w if w & 0x0ff0_0fff == 0x0250_0001 && rn < 15 && rd < 15 => {
                plan.read(&mut code, Ax, reg(rn));
                code.emit(&[0x83, 0xe8, 1]); // SUBS #1
                plan.write(&mut code, reg(rd), Ax);
                // ARM subtraction sets C on no borrow. MOV and SETcc preserve flags.
                for (cc, flag) in [(8, N), (4, Z), (3, C), (0, V)] {
                    code.emit(&[0x41, 0x0f, 0x90 | cc, 0x47, flag]);
                }
            }
            w if w & 0x0ff0_ffff == 0x0310_0001 && rn < 15 => {
                plan.read(&mut code, Ax, reg(rn));
                code.emit(&[0xa8, 1, 0x41, 0x0f, 0x94, 0x47, Z, 0x41, 0xc6, 0x47, N, 0]); // TST #1
            }
            w if matches!(w & 0x0fe0_0fff, 0x0580_0000 | 0x0480_0004)
                && rn < 15
                && rd < 15
                && (w >> 24 == 5 || rd != rn) =>
            {
                let store = w & (1 << 20) == 0;
                let post = w >> 24 == 4;
                plan.key32(&mut code, pc);
                plan.read(&mut code, Cx, reg(rn));
                plan.address32(&mut code, backend, store);
                if store {
                    plan.read(&mut code, Ax, reg(rd));
                }
                if backend.is_shadow() {
                    code.emit(&[0x67]);
                }
                code.emit(&[if store { 0x89 } else { 0x8b }, 0x01]); // [ecx] or [rcx]
                if !store {
                    plan.write(&mut code, reg(rd), Ax);
                }
                if post {
                    plan.read(&mut code, Ax, reg(rn));
                    code.emit(&[0x83, 0xc0, 4]);
                    plan.write(&mut code, reg(rn), Ax);
                }
            }
            _ => return Err(format!("unsupported trace word {word:#010x} at {pc:#010x}")),
        }
        if let Some(at) = skip {
            code.patch(at);
        }
        if end || (next - start) as usize == limit * 4 || i + 1 == words.len() {
            if !end || skip.is_some() {
                plan.key32(&mut code, next);
                code.dispatch();
            }
            blocks.push((start.into(), std::mem::take(&mut code)));
            start = next;
        }
    }
    Ok(blocks)
}
