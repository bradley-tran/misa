//! Fixed S-mode Sv39. The loader owns the root at PA 0 and only emits
//! 4 KiB leaves. Guest code cannot modify the tables or enable SUM/MXR.
use crate::abi::*;

pub const WINDOW: u64 = 1 << 39;
pub const V: u64 = 1;
pub const R: u64 = 2;
pub const W: u64 = 4;
pub const X: u64 = 8;
const U: u64 = 16;
const A: u64 = 64;
const D: u64 = 128;
pub const SP: u64 = 0x003f_ffff_f000;

#[repr(C)]
#[derive(Default)]
pub struct Context {
    pub exec: Execution,
    pub x: [u64; 32],
    // The shared prefix's fault_va is only 32 bits. fault_kind holds scause.
    pub stval: u64,
    pub shadow_pages: usize,
    // Aligned PA with the LR width (funct3 = 2 or 3) in bits 1:0. Zero is invalid.
    pub reservation: u32,
    pub fcsr: u32,
    pub f: [u64; 32],
}

const _: () = assert!(size_of::<Context>() <= PAGE);

pub fn canonical(va: u64) -> bool {
    va.wrapping_add(WINDOW / 2) < WINDOW
}

#[derive(Clone, Copy)]
#[allow(
    dead_code,
    reason = "host fetches instructions, partition handles data"
)]
pub enum Access {
    Fetch,
    Load,
    Store,
}

#[derive(Debug, PartialEq)]
pub struct Mapping {
    pub pa: usize,
    pub writable: bool,
}

// Return scause. A malformed PTE faults on the guest VA, an out-of-RAM
// table or data access raises an access fault. Never narrow a physical PPN.
pub fn walk(ram: &mut [u64], va: u64, access: Access) -> Result<Mapping, u32> {
    let (permission, fault, denied) = match access {
        Access::Fetch => (X, 1u32, 12u32),
        Access::Load => (R, 5, 13),
        Access::Store => (W, 7, 15),
    };
    if !canonical(va) {
        return Err(denied);
    }
    let bytes = size_of_val(ram) as u64;
    let mut table = 0;
    for shift in [30, 21, 12] {
        let offset = table + ((va >> shift) & 511) * 8;
        if offset >= bytes {
            return Err(fault);
        }
        let pte = &mut ram[offset as usize / 8];
        let bits = *pte;
        if bits >> 54 != 0 || bits & V == 0 || bits & (R | W) == W || bits & U != 0 {
            return Err(denied);
        }
        table = (bits >> 10) << 12;
        if shift != 12 {
            if bits & (R | W | X | A | D) != 0 {
                return Err(denied);
            }
            continue;
        }
        if bits & permission == 0 {
            return Err(denied);
        }
        let pa = table | (va & 4095);
        if pa >= bytes {
            return Err(fault);
        }
        *pte |= A | if permission == W { D } else { 0 };
        return Ok(Mapping {
            pa: pa as usize,
            writable: *pte & (W | D) == W | D,
        });
    }
    Err(denied)
}

// PML4[1] points at pool page zero. The VP exclusively owns the zeroed
// pool and grows the tree monotonically. On exhaustion the caller can
// complete just this checked access through the direct mapping.
#[cfg(any(not(misa_host), test))]
pub fn shadow(pool: &mut [u64], used: &mut usize, address: u64, mapping: Mapping) -> bool {
    let mut base = 0;
    let capacity = pool.len() / 512;
    for shift in [30, 21] {
        let Some(slot) = pool.get_mut(base + (address as usize >> shift & 511)) else {
            return false;
        };
        if *slot == 0 {
            if *used >= capacity {
                return false;
            }
            *slot = (SHADOW + *used * PAGE) as u64 | 3;
            *used += 1;
        }
        // Discard hardware A/D bits when recovering the child GPA.
        base = ((*slot as usize & !(PAGE - 1)) - SHADOW) / 8;
    }
    let flags = if mapping.writable { 3 } else { 1 };
    let leaf = (1 << 63) | (RAM + (mapping.pa & !(PAGE - 1))) as u64 | flags;
    let Some(slot) = pool.get_mut(base + (address as usize >> 12 & 511)) else {
        return false;
    };
    *slot = leaf;
    true
}
