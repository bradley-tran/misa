//! ARM and Thumb guests and the register-mapping traces share the x64 emitter.
mod jit;
mod measure;
mod program;
mod reference;
#[cfg(test)]
mod tests;
mod traces;
pub use measure::{run, run_guided};
pub(crate) use program::linux as linux_guest;
pub use program::{run_elf, run_linux};

use crate::{
    abi::*,
    arm_system::{Context, FETCH_FAULT, INSTRUCTION_FAULT, State, System, TARGET_FAULT},
    execution::{Code, Field, FlatVm, Plan, Scratch, Scratch::*, Width},
};
use jit::translate;
use std::mem::offset_of;

const BACKENDS: [Backend; 2] = [Backend::Shadow, Backend::Tlb256];

const BASE: u32 = 0x8000_0000;
const STOP: u32 = 0xe120_0070; // BKPT #0

fn context(vm: &mut FlatVm) -> &mut Context {
    // SAFETY: the stopped VP owns the entire page, with an aligned
    // Execution prefix followed by integer-only ARM state.
    unsafe { &mut *vm.context_page().as_mut_ptr().cast() }
}

fn state(vm: &mut FlatVm) -> &mut State {
    const {
        assert!(size_of::<State>() + size_of::<Execution>() <= 128);
    }
    &mut context(vm).cpu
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
struct Variant<'a> {
    name: &'static str,
    legacy: bool,
    pinned: &'a [usize],
}

const VARIANTS: [Variant<'static>; 5] = [
    Variant {
        name: "legacy",
        legacy: true,
        pinned: &[],
    },
    Variant {
        name: "memory",
        legacy: false,
        pinned: &[],
    },
    Variant {
        name: "fixed4",
        legacy: false,
        pinned: &[0, 1, 2, 3],
    },
    Variant {
        name: "fixed6",
        legacy: false,
        pinned: &[0, 1, 2, 3, 4, 5],
    },
    Variant {
        name: "fixed8",
        legacy: false,
        pinned: &[0, 1, 2, 3, 4, 5, 6, 7],
    },
];

impl Variant<'_> {
    fn plan(self) -> Plan {
        Plan::new(
            self.legacy,
            &self.pinned.iter().copied().map(reg).collect::<Vec<_>>(),
        )
    }

    fn unpinned(self, counts: &[u64; 15]) -> u64 {
        counts
            .iter()
            .enumerate()
            .filter(|(r, _)| !self.pinned.contains(r))
            .map(|(_, count)| count)
            .sum()
    }
}
