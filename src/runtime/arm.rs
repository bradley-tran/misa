//! Supervisor-only partition helpers. No host calls on guest exceptions.
use super::{install_shadow, invalidate_mappings, stop};
use crate::{
    abi::*,
    arm_system::{Context, Effect, FETCH_FAULT, SWAP_ACCESS, USER_ACCESS, mmu, shadow},
};

// SAFETY: called only from the single VP with the host stopped. Each
// invocation borrows the aligned context and disjoint RAM once. The
// returned references never escape the helper or span generated code.
unsafe fn memory<'a>() -> (&'a mut Context, &'a [u32]) {
    unsafe {
        let ctx = &mut *((HIGH + STATE) as *mut Context);
        let size = (ctx.board.ram_bytes as usize).max(RAM_SIZE);
        (
            ctx,
            core::slice::from_raw_parts((HIGH + RAM) as *const u32, size / 4),
        )
    }
}

#[unsafe(no_mangle)]
extern "C" fn arm_fetch() -> u32 {
    fetch(None)
}

#[unsafe(no_mangle)]
extern "C" fn arm_reuse_fetch() -> u32 {
    fetch(Some(CacheLayout::BASE))
}

#[unsafe(no_mangle)]
extern "C" fn arm_disk_fetch() -> u32 {
    fetch(Some(CacheLayout::ARM_DISK))
}

#[inline(always)]
fn probe(
    index: usize,
    layout: CacheLayout,
    key: u32,
    ram: &[u32],
    pa: Option<usize>,
    counts: &mut ReuseCounts,
) -> Option<usize> {
    counts.probes += 1;
    let first = CachedBlock::slot(key) * layout.ways;
    for way in 0..layout.ways {
        // SAFETY: the host maps a complete read-only index for each enabled
        // arena. The 16-bit hash selects a full set within that index.
        let block = unsafe { *(index as *const CachedBlock).add(first + way) };
        if !block.matches_arm(key, layout) {
            continue;
        }
        let Some(pa) = pa else {
            counts.denied += 1;
            return None;
        };
        if !same_instructions(ram, pa, index + layout.index(), block) {
            counts.changed += 1;
            return None;
        }
        counts.hits += 1;
        return Some(index + layout.code_offset() + block.code as usize);
    }
    None
}

// One permissions walk serves both arenas and translation. A denied fetch
// takes the ordinary abort path exactly once, even with two matching tags.
#[inline(always)]
fn fetch(cache: Option<CacheLayout>) -> u32 {
    let (ctx, ram) = unsafe { memory() };
    let key = ctx.exec.key as u32;
    let pc = key & !1;
    let index = HIGH + RAM + core::mem::size_of_val(ram);
    let walk = mmu::walk(ram, &ctx.sys, pc, false);
    let target = cache.and_then(|layout| {
        if ctx.exec.key != u64::from(key) {
            return None;
        }
        let pa = walk.ok().map(|m| m.pa);
        if ctx.has_retained != 0 {
            probe(index + layout.size(), layout, key, ram, pa, &mut ctx.reuse)
                .or_else(|| probe(index, layout, key, ram, pa, &mut ctx.retained))
        } else {
            probe(index, layout, key, ram, pa, &mut ctx.reuse)
        }
    });
    match walk {
        Ok(hit) => {
            ctx.fetch_pa = hit.pa as u32;
            if ctx.board.ram_bytes != 0
                && ctx.board.fetch_va == 0
                && pc == 0xc000_0000 + ctx.fetch_pa
                && ctx.sys.cp.c1 & 1 != 0
            {
                ctx.board.fetch_va = pc;
                ctx.board.fetch_pa = ctx.fetch_pa;
            }
            if let Some(target) = target {
                let slot = HIGH + dispatch_slot(ctx.exec.key);
                // SAFETY: the single VP owns the aligned two-qword L1 slot.
                unsafe { (slot as *mut [u64; 2]).write([ctx.exec.key, target as u64]) };
                return 2;
            }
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

// The walker preserves the low 10 bits. matches_arm bounds the entire
// block to that subpage and bounds the aligned read-only snapshot.
fn same_instructions(ram: &[u32], pa: usize, snapshots: usize, block: CachedBlock) -> bool {
    let source = snapshots + block.source as usize;
    if block.pc & 1 == 0 {
        for i in 0..block.bytes as usize / 4 {
            // SAFETY: each snapshot word lies inside the checked range.
            let Some(&word) = ram.get(pa / 4 + i) else {
                stop::<BUG>()
            };
            if word != unsafe { *(source as *const u32).add(i) } {
                return false;
            }
        }
    } else {
        for i in 0..block.bytes as usize / 2 {
            let offset = pa + i * 2;
            let Some(&word) = ram.get(offset / 4) else {
                stop::<BUG>()
            };
            let half = (word >> ((offset & 2) * 8)) as u16;
            // SAFETY: each snapshot halfword lies inside the checked range.
            if half != unsafe { *(source as *const u16).add(i) } {
                return false;
            }
        }
    }
    true
}

#[unsafe(no_mangle)]
extern "C" fn arm_trap() {
    let (ctx, ram) = unsafe { memory() };
    if ctx.board.ram_bytes != 0 && ctx.exec.fault_kind != crate::arm_system::BOARD_IRQ {
        let pc = ctx.exec.key as u32 & !1;
        let word = mmu::walk(ram, &ctx.sys, pc, false).map_or(0, |h| ram[h.pa / 4]);
        ctx.board.fault(pc, ctx.exec.fault_kind, word);
    }
    let effect = ctx.trap().unwrap_or_else(|| stop::<BUG>());
    apply(ctx, effect);
}

fn apply(ctx: &mut Context, effect: Effect) {
    let data = matches!(effect, Effect::Switch | Effect::Flush);
    let retained = ctx.paging != shadow::Policy::Single;
    // L1 has no address-space tag. All policies retain exactly the
    // original code invalidation and L2 validation rules.
    invalidate_mappings(
        data || effect == Effect::Code,
        data && !retained,
        ctx.exec.tlb_mask,
        false,
    );
    if data {
        if retained {
            shadow::transition(ctx, effect == Effect::Flush);
        } else {
            ctx.mapping.invalidations += 1;
            ctx.mapping.reloads += u64::from(ctx.exec.tlb_mask == 0);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn arm_instruction(word: u32) -> u32 {
    let (ctx, _) = unsafe { memory() };
    let effect = ctx.instruction(word);
    apply(ctx, effect);
    u32::from(effect == Effect::Result)
}

enum Refill {
    Cached(mmu::Mapping),
    Once(u64),
}

fn resolve(va: u32, store: bool, shadow: bool, access: u64) -> Option<Refill> {
    let (ctx, ram) = unsafe { memory() };
    let special = access as u32 & (USER_ACCESS | SWAP_ACCESS);
    if special == 0 && ctx.exec.tlb_mask != if shadow { 0 } else { 255 } {
        stop::<BUG>()
    }
    ctx.exec.faults += u32::from(shadow);
    let fsr = match mmu::translate_as(ram, &ctx.sys, va, store, special == USER_ACCESS) {
        Ok(hit) if hit.pa / 4 < ram.len() => {
            ctx.exec.refills += 1;
            return Some(if special == 0 && mmu::whole_page(ram, &ctx.sys, va, hit) {
                Refill::Cached(hit)
            } else {
                Refill::Once((HIGH + RAM + hit.pa) as u64)
            });
        }
        Ok(hit) => {
            // R8 carries the width and original store value. Perform the
            // device operation once, then complete the generated access
            // against a private word without publishing a mapping.
            if ctx.board.disk != 0
                && hit.pa & !(PAGE - 1) == VIRTIO as usize
                && hit.pa & 3 == 0
                && access as u32 & 255 == 4
                && special != SWAP_ACCESS
            {
                ctx.board.last_pa = hit.pa as u32;
                ctx.board.block_store = store.into();
                ctx.board.data = (access >> 32) as u32;
                ctx.board.mmio += 1;
                let data = &raw mut ctx.board.data;
                // SAFETY: no context or RAM borrows cross this exit. The host
                // completes DMA and supplies read data with the VP stopped.
                // WHP resumes at the next instruction with the same registers.
                unsafe {
                    core::arch::asm!("out {port}, al", port = const SYNC_MMIO, options(nostack, preserves_flags))
                }
                return Some(Refill::Once(data as u64));
            }
            if ctx.board.ram_bytes != 0
                && special != SWAP_ACCESS
                && let Some(value) = ctx.board.access(
                    ctx.exec.key as u32,
                    hit.pa as u32,
                    access as u32 & 255,
                    store.then_some((access >> 32) as u32),
                )
            {
                ctx.board.data = value;
                return Some(Refill::Once((&raw mut ctx.board.data) as u64));
            }
            8
        }
        Err(fsr) => fsr,
    };
    ctx.exec.fault_kind = if store { WRITE_FAULT } else { READ_FAULT };
    ctx.exec.fault_va = va;
    ctx.sys.cp.dfsr = fsr;
    None
}

#[unsafe(no_mangle)]
extern "C" fn arm_shadow(address: u64, error: u64, access: u64) -> u64 {
    if address > u32::MAX as u64 || !matches!(error, 0 | 2 | 3) {
        stop::<BUG>()
    }
    let va = address as u32;
    match resolve(va, error & 2 != 0, true, access) {
        None => 1,
        Some(Refill::Once(address)) => address,
        Some(Refill::Cached(hit)) => {
            let (ctx, ram) = unsafe { memory() };
            if ctx.paging == shadow::Policy::Single {
                install_shadow(va, hit.pa, hit.writable, true);
            } else {
                shadow::install(ctx, ram, va, hit);
            }
            0
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn arm_refill(va: u32, store: u32, access: u64) -> u64 {
    let hit = match resolve(va, store != 0, false, access) {
        Some(Refill::Once(address)) => return address,
        Some(Refill::Cached(hit)) => hit,
        None => return 0,
    };
    let index = (va as usize >> 12) & 255;
    // SAFETY: the single VP owns all 256 entries.
    unsafe {
        ((HIGH + TLB) as *mut Entry)
            .add(index)
            .write(Entry::new(va, hit.pa, hit.writable));
    }
    (HIGH + RAM + hit.pa) as u64
}
