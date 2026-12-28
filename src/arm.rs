//! ARM and Thumb guests and the register-mapping traces share the x64 emitter.
mod jit;
mod measure;
mod program;
mod reference;
#[cfg(test)]
mod tests;
mod traces;
pub use measure::run;
pub use program::run_elf;

use crate::{
    abi::*,
    execution::{Code, Field, FlatVm, Plan, Scratch::*, Width},
};
use jit::translate;
use std::mem::offset_of;

const TARGET_FAULT: u32 = 4;
const INSTRUCTION_FAULT: u32 = 5;
const FETCH_FAULT: u32 = 6;
const BACKENDS: [Backend; 2] = [Backend::Shadow, Backend::Tlb256];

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
    q: u8,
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
const Q: u8 = (size_of::<Execution>() + offset_of!(State, q)) as u8;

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
