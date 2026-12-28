//! Supervisor-only partition helpers. No host calls on guest exceptions.
use super::{install_shadow, invalidate_mappings, stop};
use crate::{
    abi::*,
    arm_system::{Context, Effect, FETCH_FAULT, mmu},
};

// SAFETY: called only from the single VP with the host stopped. Each
// invocation borrows the aligned context and disjoint RAM once. The
// returned references never escape the helper or span generated code.
unsafe fn memory<'a>() -> (&'a mut Context, &'a [u32]) {
    unsafe {
        (
            &mut *((HIGH + STATE) as *mut Context),
            core::slice::from_raw_parts((HIGH + RAM) as *const u32, RAM_SIZE / 4),
        )
    }
}

#[unsafe(no_mangle)]
extern "C" fn arm_fetch() -> u32 {
    let (ctx, ram) = unsafe { memory() };
    let pc = ctx.exec.key as u32 & !1;
    match mmu::walk(ram, &ctx.sys, pc, false) {
        Ok(hit) => {
            ctx.fetch_pa = hit.pa as u32;
            // A Thumb call may need the first halfword of a discontiguous
            // subpage. Pass any lookahead fault to the translator, which
            // will deliver it only if execution actually reaches the call.
            ctx.suffix_fsr = 0;
            if ctx.exec.key & 1 != 0
                && (hit.pa & 1023) >= 1024 - 2 * BLOCK_WORDS
                && ram
                    .get((hit.pa | 1023) / 4)
                    .is_some_and(|word| word >> 27 == 0b11110)
            {
                match mmu::walk(ram, &ctx.sys, (pc | 1023).wrapping_add(1), false) {
                    Ok(next) => ctx.suffix_pa = next.pa as u32,
                    Err(fsr) => ctx.suffix_fsr = fsr,
                }
            }
            1
        }
        Err(fsr) => {
            ctx.exec.left -= 1;
            ctx.exec.fault_kind = FETCH_FAULT;
            ctx.exec.fault_va = pc;
            ctx.sys.cp.ifsr = fsr;
            0
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn arm_trap() {
    let (ctx, _) = unsafe { memory() };
    if ctx.trap().is_none() {
        stop::<BUG>()
    }
    invalidate_mappings(true, true, ctx.exec.tlb_mask, false);
}

#[unsafe(no_mangle)]
extern "C" fn arm_instruction(word: u32) -> u32 {
    let (ctx, _) = unsafe { memory() };
    let effect = ctx.instruction(word);
    let flush = effect == Effect::Flush;
    invalidate_mappings(
        flush || effect == Effect::Code,
        flush,
        ctx.exec.tlb_mask,
        false,
    );
    u32::from(effect == Effect::Result)
}

fn resolve(va: u32, store: bool, shadow: bool) -> Option<(mmu::Mapping, bool)> {
    let (ctx, ram) = unsafe { memory() };
    if ctx.exec.tlb_mask != if shadow { 0 } else { 255 } {
        stop::<BUG>()
    }
    ctx.exec.faults += u32::from(shadow);
    match mmu::walk(ram, &ctx.sys, va, store) {
        Ok(hit) => {
            ctx.exec.refills += 1;
            Some((hit, mmu::whole_page(ram, &ctx.sys, va, hit)))
        }
        Err(fsr) => {
            ctx.exec.fault_kind = if store { WRITE_FAULT } else { READ_FAULT };
            ctx.exec.fault_va = va;
            ctx.sys.cp.dfsr = fsr;
            None
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn arm_shadow(address: u64, error: u64) -> u64 {
    if address > u32::MAX as u64 || !matches!(error, 0 | 2 | 3) {
        stop::<BUG>()
    }
    let va = address as u32;
    match resolve(va, error & 2 != 0, true) {
        None => 1,
        Some((hit, false)) => (HIGH + RAM + hit.pa) as u64,
        Some((hit, true)) => {
            install_shadow(va, hit.pa, hit.writable, true);
            0
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn arm_refill(va: u32, store: u32) -> u64 {
    let Some((hit, cache)) = resolve(va, store != 0, false) else {
        return 0;
    };
    if cache {
        let index = (va as usize >> 12) & 255;
        // SAFETY: the single VP owns all 256 entries.
        unsafe {
            ((HIGH + TLB) as *mut Entry)
                .add(index)
                .write(Entry::new(va, hit.pa, hit.writable));
        }
    }
    (HIGH + RAM + hit.pa) as u64
}
