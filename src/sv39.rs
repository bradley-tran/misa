//! RV64 Bare and Sv39 translation for instruction fetches and data accesses.
use crate::abi::*;

pub const WINDOW: u64 = 1 << 39;
pub const V: u64 = 1;
pub const R: u64 = 2;
pub const W: u64 = 4;
pub const X: u64 = 8;
pub const U: u64 = 16;
pub const A: u64 = 64;
pub const D: u64 = 128;
pub const SP: u64 = 0x003f_ffff_f000;
pub const MODE: u64 = 8 << 60;
pub const PPN: u64 = (1 << 44) - 1;
pub const FS: u64 = 3 << 13;

// Store only writable sstatus bits. UXL and SD are derived on CSR reads.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct System {
    pub user: u32,
    pub vector_set: u32,
    pub sstatus: u64,
    pub stvec: u64,
    pub sscratch: u64,
    pub sepc: u64,
    pub scause: u64,
    pub stval: u64,
    pub satp: u64,
}

impl System {
    // The freestanding runner always uses the loader's root at PA zero.
    pub fn fixed() -> Self {
        Self {
            satp: MODE,
            sstatus: FS,
            ..Self::default()
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Fetch {
    pub pa: u32,
    // Zero means no split. A second halfword may live at PA zero.
    pub suffix_plus_one: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PagingStats {
    pub large: u32,
    pub upgrades: u32,
    pub peak_pages: u32,
    pub fallbacks: u32,
    pub invalidations: u32,
    pub reloads: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct Context {
    pub exec: Execution,
    pub x: [u64; 32],
    // The shared prefix's fault_va is only 32 bits. fault_kind holds scause.
    pub fault_value: u64,
    pub shadow_pages: usize,
    // Aligned PA with the LR width (funct3 = 2 or 3) in bits 1:0. Zero is invalid.
    pub reservation: u32,
    pub fcsr: u32,
    pub f: [u64; 32],
    pub sys: System,
    pub rvc: u32,
    pub fetch: Fetch,
    // Only the RV64 benchmark opts into 2 MiB shadow leaves.
    pub large_pages: u32,
    pub paging: PagingStats,
}

const _: () = assert!(size_of::<Context>() <= PAGE);

pub fn canonical(va: u64) -> bool {
    va.wrapping_add(WINDOW / 2) < WINDOW
}

#[derive(Clone, Copy)]
#[allow(
    dead_code,
    reason = "only the separately linked partition runtime performs guest loads"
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
    pub leaf_shift: u8, // zero for Bare
}

// Return scause. A malformed PTE faults on the guest VA, an out-of-RAM
// table or data access raises an access fault. Never narrow a physical PPN.
pub fn walk(ram: &mut [u64], sys: &System, va: u64, access: Access) -> Result<Mapping, u32> {
    let (permission, fault, denied) = match access {
        Access::Fetch => (X, 1u32, 12u32),
        Access::Load if sys.sstatus & u64::from(MXR) != 0 => (R | X, 5, 13),
        Access::Load => (R, 5, 13),
        Access::Store => (W, 7, 15),
    };
    let bytes = size_of_val(ram) as u64;
    if sys.satp == 0 {
        return if va < bytes {
            Ok(Mapping {
                pa: va as usize,
                writable: true,
                leaf_shift: 0,
            })
        } else {
            Err(fault)
        };
    }
    if !canonical(va) {
        return Err(denied);
    }
    let mut table = (sys.satp & PPN) << 12;
    for shift in [30, 21, 12] {
        let offset = table + ((va >> shift) & 511) * 8;
        if offset >= bytes {
            return Err(fault);
        }
        let pte = &mut ram[offset as usize / 8];
        let bits = *pte;
        if bits >> 54 != 0 || bits & V == 0 || bits & (R | W) == W {
            return Err(denied);
        }
        table = (bits >> 10) << 12;
        if bits & (R | X) == 0 {
            if bits & (U | A | D) != 0 {
                return Err(denied);
            }
            continue;
        }
        let allowed = if sys.user != 0 {
            bits & U != 0
        } else {
            bits & U == 0 || (!matches!(access, Access::Fetch) && sys.sstatus & u64::from(SUM) != 0)
        };
        let mask = (1u64 << shift) - 1;
        if !allowed || bits & permission == 0 || table & mask != 0 {
            return Err(denied);
        }
        let pa = table | (va & mask);
        if pa >= bytes {
            return Err(fault);
        }
        *pte |= A | if permission == W { D } else { 0 };
        return Ok(Mapping {
            pa: pa as usize,
            writable: *pte & (W | D) == W | D,
            leaf_shift: shift,
        });
    }
    Err(denied)
}

// Walk a second page only on entry to a split instruction. A failed
// second walk reports its own VA while the dispatch key remains the PC.
pub fn fetch(ram: &mut [u64], sys: &System, pc: u64, rvc: bool) -> Result<Fetch, (u32, u64)> {
    let at = walk(ram, sys, pc, Access::Fetch)
        .map_err(|cause| (cause, pc))?
        .pa;
    let mut suffix_plus_one = 0;
    if rvc && at % PAGE == PAGE - 2 && (*ram.get(at / 8).ok_or((1, pc))? >> 48) & 3 == 3 {
        let next = pc.wrapping_add(2);
        suffix_plus_one = walk(ram, sys, next, Access::Fetch)
            .map_err(|cause| (cause, next))?
            .pa as u32
            + 1;
    }
    Ok(Fetch {
        pa: at as u32,
        suffix_plus_one,
    })
}

// PML4[1] points at pool page zero. The VP exclusively owns the zeroed
// pool and grows the tree monotonically. On exhaustion the caller can
// complete just this checked access through the direct mapping.
#[cfg(any(not(misa_host), test))]
pub fn shadow(pool: &mut [u64], ctx: &mut Context, address: u64, mapping: Mapping) -> bool {
    const LARGE: u64 = 1 << 7;
    const _: () = assert!(RAM.is_multiple_of(SHADOW_SPAN));
    let flags = (1 << 63) | if mapping.writable { 3 } else { 1 };
    let mut base = 0;
    let capacity = pool.len() / 512;
    for shift in [30, 21] {
        let Some(slot) = pool.get_mut(base + (address as usize >> shift & 511)) else {
            return false;
        };
        // One Sv39 PTE governs the entire span, including its A/D bits.
        // A clean writable leaf takes a second walk on the first store.
        // Keep an existing 4 KiB table until the next global invalidation.
        if shift == 21 && ctx.large_pages != 0 && (*slot == 0 || *slot & LARGE != 0) {
            let mask = SHADOW_SPAN - 1;
            let pa = mapping.pa & !mask;
            if mapping.leaf_shift >= 21
                && (mapping.pa ^ address as usize) & mask == 0
                && pa + SHADOW_SPAN <= RAM_SIZE
            {
                ctx.paging.large += u32::from(*slot == 0);
                *slot = (RAM + pa) as u64 | flags | LARGE;
                return true;
            }
        }
        // A guest could replace a superpage without fencing. Never follow
        // its data GPA as a child table. Retry this checked access directly.
        if *slot & LARGE != 0 {
            return false;
        }
        if *slot == 0 {
            if ctx.shadow_pages >= capacity {
                return false;
            }
            *slot = (SHADOW + ctx.shadow_pages * PAGE) as u64 | 3;
            ctx.shadow_pages += 1;
            ctx.paging.peak_pages = ctx.paging.peak_pages.max(ctx.shadow_pages as u32);
        }
        // Discard hardware A/D bits when recovering the child GPA.
        base = ((*slot as usize & !(PAGE - 1)) - SHADOW) / 8;
    }
    let leaf = (RAM + (mapping.pa & !(PAGE - 1))) as u64 | flags;
    let Some(slot) = pool.get_mut(base + (address as usize >> 12 & 511)) else {
        return false;
    };
    *slot = leaf;
    true
}
