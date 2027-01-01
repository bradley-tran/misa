//! RV64 data refills, atomics, instruction fences and FP run on the VP.
use crate::{
    abi::*,
    stop,
    sv39::{self, Access, Context, Mapping, WINDOW},
};
use core::arch::asm;

#[path = "../rv64/atomic.rs"]
mod atomic;
#[path = "../rv64/float.rs"]
mod float;

#[unsafe(no_mangle)]
extern "C" fn rv64_instruction(word: u32) -> u32 {
    // SAFETY: the running VP owns the context and disjoint guest RAM.
    let ctx = unsafe { &mut *((HIGH + STATE) as *mut Context) };
    if word & 0x7f == 0x2f {
        let ram =
            unsafe { core::slice::from_raw_parts_mut((HIGH + RAM) as *mut u64, RAM_SIZE / 8) };
        if let Err((cause, value)) = atomic::execute(ctx, ram, word) {
            ctx.exec.fault_kind = cause;
            ctx.stval = value;
            return 1;
        }
    } else if word & 0x7f == 0x0f {
        // FENCE.I ends the block. Only instruction entry points are stale.
        crate::invalidate_mappings(true, false, ctx.exec.tlb_mask, false);
    } else if float::execute(ctx, word).is_none() {
        ctx.exec.fault_kind = 2;
        ctx.stval = word.into();
        return 1;
    }
    ctx.exec.key = ctx.exec.key.wrapping_add(4);
    0
}

fn resolve(ctx: &mut Context, va: u64, store: bool, shadow: bool) -> Option<Mapping> {
    if shadow != (ctx.exec.tlb_mask == 0) {
        stop::<BUG>();
    }
    ctx.exec.faults += u32::from(shadow);
    // SAFETY: RAM is disjoint from the VP context and tables in the
    // shadow pool. Only this VP is running and no guest access is live.
    let ram = unsafe { core::slice::from_raw_parts_mut((HIGH + RAM) as *mut u64, RAM_SIZE / 8) };
    let access = if store { Access::Store } else { Access::Load };
    match sv39::walk(ram, va, access) {
        Ok(hit) => {
            ctx.exec.refills += 1;
            Some(hit)
        }
        Err(cause) => {
            ctx.exec.fault_kind = cause;
            ctx.stval = va;
            None
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn rv64_shadow(address: u64, error: u64) -> u64 {
    if !(WINDOW..2 * WINDOW).contains(&address) || !matches!(error, 0 | 2 | 3) {
        stop::<BUG>();
    }
    let va = ((address as i64) << 25 >> 25) as u64;
    // SAFETY: the synchronous fault owns the aligned VP state page.
    let ctx = unsafe { &mut *((HIGH + STATE) as *mut Context) };
    let Some(hit) = resolve(ctx, va, error & 2 != 0, true) else {
        return 1;
    };
    let direct = (HIGH + RAM + hit.pa) as u64;
    // SAFETY: the entire pool is private to this VP and disjoint from
    // the runtime tables, context and guest RAM. No translations are global.
    unsafe {
        let pool = core::slice::from_raw_parts_mut((HIGH + SHADOW) as *mut u64, SHADOW_SIZE / 8);
        if !sv39::shadow(pool, &mut ctx.shadow_pages, address, hit) {
            return direct;
        }
        asm!("invlpg [{}]", in(reg) address, options(nostack, preserves_flags));
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn rv64_refill(va: u64, store: u32) -> u64 {
    // SAFETY: the synchronous refill owns the aligned VP state page.
    let ctx = unsafe { &mut *((HIGH + STATE) as *mut Context) };
    let Some(hit) = resolve(ctx, va, store != 0, false) else {
        return 0;
    };
    // The JIT validates canonicality before lookup, so these 27 VPN bits
    // uniquely identify the guest page, including the upper half.
    let vpn = ((va & (WINDOW - 1)) >> 12) as u32;
    let index = (vpn & ctx.exec.tlb_mask) as usize;
    if index >= Backend::Tlb1024.entries() {
        stop::<BUG>();
    }
    let direct = (HIGH + RAM + hit.pa) as u64;
    let entry = Entry {
        read: vpn + 1,
        write: if hit.writable { vpn + 1 } else { 0 },
        bias: direct.wrapping_sub(va),
    };
    // SAFETY: the index is within the VP's dedicated TLB range.
    unsafe { ((HIGH + TLB) as *mut Entry).add(index).write(entry) };
    direct
}
