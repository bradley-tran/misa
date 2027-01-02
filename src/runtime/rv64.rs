//! RV64 supervisor dispatch, exceptions and data refills on the VP.
use crate::{
    abi::*,
    guest::Effect,
    stop,
    sv39::{self, Access, Context, Mapping, WINDOW},
};
use core::arch::asm;

#[path = "../rv64/atomic.rs"]
mod atomic;
#[path = "../rv64/float.rs"]
mod float;
#[path = "../rv64/supervisor.rs"]
mod supervisor;

// SAFETY: the caller owns the stopped-at-miss or faulting VP. The context
// and guest RAM are disjoint and neither borrow spans any generated code.
unsafe fn memory<'a>() -> (&'a mut Context, &'a mut [u64]) {
    unsafe {
        let ctx = &mut *((HIGH + STATE) as *mut Context);
        let words = ctx.sys.config.bytes as usize / 8;
        (
            ctx,
            core::slice::from_raw_parts_mut((HIGH + RAM) as *mut u64, words),
        )
    }
}

#[unsafe(no_mangle)]
extern "C" fn rv64_fetch() -> u32 {
    fetch(false)
}

#[unsafe(no_mangle)]
extern "C" fn rv64_reuse_fetch() -> u32 {
    fetch(true)
}

// Each saved instruction is part of the same checked page. Use halfwords
// even for 32-bit instructions, which may start at PC + 2.
fn unchanged(ram: &[u64], pa: usize, snapshots: usize, block: Rv64Block) -> bool {
    let source = (snapshots + block.source()) as *const u16;
    for i in 0..block.bytes() / 2 {
        let at = pa + i * 2;
        let Some(&word) = ram.get(at / 8) else { stop::<BUG>() };
        let half = (word >> ((at & 6) * 8)) as u16;
        // SAFETY: matches bounds the complete aligned snapshot.
        if half != unsafe { *source.add(i) } {
            return false;
        }
    }
    true
}

#[inline(always)]
fn fetch(reuse: bool) -> u32 {
    let (ctx, ram) = unsafe { memory() };
    let pc = ctx.exec.key;
    let index = HIGH + RAM + size_of_val(ram);
    let candidate = if reuse {
        ctx.reuse.probes += 1;
        // SAFETY: only the reuse dispatcher reaches here. Its host appends
        // a read-only, complete 65536-entry index immediately after RAM.
        let block = unsafe { *(index as *const Rv64Block).add(Rv64Block::slot(pc)) };
        block.matches(pc, ctx.sys.satp == 0, ctx.rvc != 0).then_some(block)
    } else {
        None
    };
    // This single walk also sets A and supplies the host on a miss.
    match sv39::fetch(ram, &ctx.sys, pc, ctx.rvc != 0) {
        Ok(fetch) => {
            if ctx.sys.config.sbi != 0
                && ctx.sys.satp != 0
                && ctx.exec.key != ctx.sys.config.base + u64::from(fetch.pa)
            {
                ctx.sv39_fetch = 1;
            }
            ctx.fetch = fetch;
            if let Some(block) = candidate {
                if fetch.suffix_plus_one == 0 && unchanged(ram, fetch.pa as usize, index + L2_INDEX, block) {
                    let slot = HIGH + dispatch_slot(pc);
                    let target = index + CacheLayout::BASE.code_offset() + block.code as usize;
                    // SAFETY: the VP exclusively owns the aligned L1 slot.
                    unsafe { (slot as *mut [u64; 2]).write([pc, target as u64]) };
                    ctx.reuse.hits += 1;
                    return 2;
                }
                ctx.reuse.changed += 1;
            }
            1
        }
        Err((cause, value)) => {
            ctx.reuse.denied += u64::from(candidate.is_some());
            ctx.exec.left -= 1;
            ctx.sys.time = ctx.sys.time.wrapping_add(ctx.sys.config.sbi.into());
            ctx.exec.fault_kind = cause;
            ctx.fault_value = value;
            0
        }
    }
}

fn apply(ctx: &mut Context, effect: Effect) {
    if effect == Effect::TerminalTrap {
        stop::<TRAP>();
    }
    let data = matches!(effect, Effect::All | Effect::Data);
    let shadow = ctx.exec.tlb_mask == 0;
    ctx.paging.invalidations += u32::from(data);
    crate::invalidate_mappings(
        matches!(effect, Effect::All | Effect::Code),
        data && !shadow,
        ctx.exec.tlb_mask,
        false,
    );
    if data && shadow {
        // The sparse pool is allocated in order, starting with the PDPT.
        // Clear every used page before reuse, including partial allocations.
        // SAFETY: the VP owns the pool. The direct map stays in PML4[0].
        unsafe {
            crate::clear(HIGH + SHADOW, ctx.shadow_pages * PAGE);
            asm!("mov rax, cr3", "mov cr3, rax", out("rax") _, options(nostack, preserves_flags));
        }
        ctx.shadow_pages = 1;
        ctx.paging.reloads += 1;
    }
}

#[unsafe(no_mangle)]
extern "C" fn rv64_poll() {
    let (ctx, _) = unsafe { memory() };
    let effect = supervisor::interrupt(ctx);
    apply(ctx, effect);
}

#[unsafe(no_mangle)]
extern "C" fn rv64_trap() {
    let (ctx, _) = unsafe { memory() };
    if ctx.event == u32::from(MMIO) {
        return; // dispatcher exits after the fault frame has unwound
    }
    let effect = supervisor::trap(ctx);
    apply(ctx, effect);
}

#[unsafe(no_mangle)]
extern "C" fn rv64_system(word: u32) -> u32 {
    let (ctx, _) = unsafe { memory() };
    let effect = supervisor::execute(ctx, word).unwrap_or_else(|(cause, value)| {
        ctx.exec.fault_kind = cause;
        ctx.fault_value = value;
        supervisor::trap(ctx)
    });
    if effect == Effect::Result {
        return 1;
    }
    apply(ctx, effect);
    0
}

#[unsafe(no_mangle)]
extern "C" fn rv64_instruction(word: u32) -> u32 {
    let (ctx, ram) = unsafe { memory() };
    if word & 0x7f == 0x2f {
        if let Err((cause, value)) = atomic::execute(ctx, ram, word) {
            ctx.exec.fault_kind = cause;
            ctx.fault_value = value;
            return 1;
        }
    } else if word & 0x7f == 0x0f {
        // FENCE.I ends the block. Only instruction entry points are stale.
        crate::invalidate_mappings(true, false, ctx.exec.tlb_mask, false);
    } else if float::execute(ctx, word).is_none() {
        ctx.exec.fault_kind = 2;
        ctx.fault_value = word.into();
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
    let ram = unsafe {
        core::slice::from_raw_parts_mut((HIGH + RAM) as *mut u64, ctx.sys.config.bytes as usize / 8)
    };
    let access = if store { Access::Store } else { Access::Load };
    match sv39::translate(ram, &ctx.sys, va, access, ctx.transfer) {
        Ok(sv39::Target::Mmio(pa)) => {
            ctx.mmio_pa = pa;
            ctx.event = MMIO.into();
            None
        }
        Ok(sv39::Target::Ram(hit)) => {
            ctx.exec.refills += 1;
            Some(hit)
        }
        Err(cause) => {
            ctx.exec.fault_kind = cause;
            ctx.fault_value = va;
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
        if !sv39::shadow(pool, ctx, address, hit) {
            ctx.paging.fallbacks += 1;
            return direct;
        }
        ctx.paging.upgrades += u32::from(error == 3);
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
    unsafe {
        let slot = ((HIGH + TLB) as *mut Entry).add(index);
        if store != 0 && (*slot).read == entry.read && (*slot).write == 0 {
            ctx.paging.upgrades += 1;
        }
        slot.write(entry);
    }
    direct
}
