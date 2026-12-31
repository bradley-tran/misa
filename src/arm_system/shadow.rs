//! ARM data mappings. Each sparse root owns four low page directories.
//! The high direct map (PDPT[4]) and the pool of leaf pages are shared.
use super::*;

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    Single = 0,
    Retained,
    Large,
}

// Selected by the v0.8.4 Linux comparison. The comparison itself always
// requests its four policies explicitly, independent of this default.
pub const DEFAULT: Policy = Policy::Large;
pub const COUNT: usize = 8;
const META: usize = 0x9_6000;
const EXTRA: usize = 0xa_0000;
const ROOT_BYTES: usize = 6 * PAGE;
const LARGE: u64 = 1 << 7;

const fn root(i: usize) -> usize {
    if i == 0 {
        PAGE
    } else {
        EXTRA + (i - 1) * ROOT_BYTES
    }
}

#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
pub struct Stats {
    pub hits: u64,
    pub misses: u64,
    pub switches: u64,
    pub evictions: u64,
    pub reloads: u64,
    pub invalidations: u64,
    pub exhausted: u64,
    pub large: u64,
    pub peak_tables: u64,
}

#[repr(C)]
struct Slot {
    tag: u32,
    last: u64, // zero means vacant
    mapped: ShadowTracker,
}

#[repr(C)]
struct Roots {
    slots: [Slot; COUNT],
    active: usize,
    clock: u64,
    // Pages at indices used.. are free and zero-filled.
    used: usize,
    pool: [u16; SHADOW_TABLES],
}

const _: () = {
    assert!(FLAT_PERMS + FLAT_PAGES <= META);
    assert!(META + size_of::<Roots>() <= EXTRA);
    assert!(root(COUNT - 1) + ROOT_BYTES <= CODE_CACHE);
    assert!(root(0) + ROOT_BYTES == 0x7000);
    assert!(RAM.is_multiple_of(SHADOW_SPAN));
};

// Called once on a zeroed partition after install_x64, before first entry.
// CR3 already points to root zero. Bind its tag lazily so a restored CPU
// and a freshly loaded supervisor both use their actual initial CP15 state.
#[cfg(misa_host)]
pub fn initialize(mem: &mut [u8]) {
    for i in 0..COUNT {
        let at = root(i);
        let mut link = |slot: usize, pa: usize| {
            mem[slot..slot + 8].copy_from_slice(&(pa as u64 | 3).to_le_bytes());
        };
        link(at, at + PAGE);
        for n in 0..4 {
            link(at + PAGE + n * 8, at + (2 + n) * PAGE);
        }
        link(at + PAGE + 32, 0x7000);
        mem[at + 2 * PAGE..at + ROOT_BYTES].fill(0);
    }
    let pool = META + core::mem::offset_of!(Roots, pool);
    for i in 0..SHADOW_TABLES {
        mem[pool + i * 2..pool + i * 2 + 2].copy_from_slice(&(i as u16).to_le_bytes());
    }
}

#[cfg(not(misa_host))]
mod runtime {
    use super::*;
    use core::arch::asm;

    // SAFETY: only the single VP enters these helpers, synchronously with
    // no other references to the dedicated metadata range. No reference
    // survives a return to the JIT. All low page directories and the leaf
    // pool are disjoint from metadata, context, RAM and the high directory.
    unsafe fn roots<'a>() -> &'a mut Roots {
        unsafe { &mut *((HIGH + META) as *mut Roots) }
    }

    fn directory(i: usize, table: usize) -> *mut u64 {
        (HIGH + root(i) + 2 * PAGE + table * 8) as *mut u64
    }

    fn entry(hit: mmu::Mapping) -> u64 {
        (1 << 63) | (RAM + (hit.pa & !(PAGE - 1))) as u64 | if hit.writable { 3 } else { 1 }
    }

    impl Roots {
        fn active_slot(&mut self) -> &mut Slot {
            self.slots
                .get_mut(self.active)
                .unwrap_or_else(|| crate::stop::<BUG>())
        }

        fn release(&mut self, i: usize) {
            if i >= COUNT {
                crate::stop::<BUG>();
            }
            self.slots[i].mapped.drain(|table| {
                let ptr = directory(i, table);
                // SAFETY: the tracker visits each populated PDE once. Only
                // non-large entries own a page from the leaf pool. Mask out
                // hardware accessed/dirty bits before returning that page.
                unsafe {
                    let pde = ptr.read_volatile();
                    ptr.write_volatile(0);
                    if pde & LARGE == 0 {
                        let page = pde as usize & !(PAGE - 1);
                        crate::clear(HIGH + page, PAGE);
                        self.used -= 1;
                        *self
                            .pool
                            .get_mut(self.used)
                            .unwrap_or_else(|| crate::stop::<BUG>()) =
                            ((page - SHADOW) / PAGE) as u16;
                    }
                }
            });
            self.slots[i].last = 0;
        }

        fn reload(&self, stats: &mut Stats) {
            // SAFETY: each CR3 has the same high mapping for this code,
            // stack and state. PCID and global translations are disabled.
            unsafe {
                asm!("mov cr3, {}", in(reg) root(self.active), options(nostack, preserves_flags))
            }
            stats.reloads += 1;
        }

        fn reset(&mut self, stats: &mut Stats) {
            for i in 0..COUNT {
                if self.slots[i].last != 0 {
                    self.release(i);
                }
            }
            stats.invalidations += 1;
            self.reload(stats);
        }

        fn select(&mut self, ctx: &mut Context) {
            let tag = (ctx.sys.cp.ttbr & 0xffff_c000) | u32::from(ctx.sys.mode() == USR);
            let stats = &mut ctx.mapping;
            self.clock += 1;
            let i = if let Some(i) = self.slots.iter().position(|s| s.last != 0 && s.tag == tag) {
                stats.hits += 1;
                i
            } else {
                stats.misses += 1;
                // Prefer the already loaded root after a global reset.
                let mut i = self.active;
                if i >= COUNT {
                    crate::stop::<BUG>();
                }
                for j in 0..COUNT {
                    if self.slots[j].last < self.slots[i].last {
                        i = j;
                    }
                }
                if self.slots[i].last != 0 {
                    self.release(i);
                    stats.evictions += 1;
                }
                self.slots[i].tag = tag;
                i
            };
            if i != self.active {
                self.active = i;
                stats.switches += 1;
                self.reload(stats);
            }
            self.active_slot().last = self.clock;
        }
    }

    pub fn transition(ctx: &mut Context, flush: bool) {
        // SAFETY: synchronous instruction/trap helper on the only VP.
        let roots = unsafe { roots() };
        if flush {
            roots.reset(&mut ctx.mapping);
        } else {
            roots.select(ctx);
        }
    }

    pub fn install(ctx: &mut Context, ram: &[u32], va: u32, hit: mmu::Mapping) {
        // SAFETY: a fault on a low guest access cannot nest inside any
        // other root helper. The helpers only touch high direct mappings.
        let roots = unsafe { roots() };
        if roots.active_slot().last == 0 {
            roots.select(ctx);
        }
        let index = va as usize / SHADOW_SPAN;
        let ptr = directory(roots.active, index);
        // SAFETY: index is bounded by the 32-bit VA. The hardware can
        // update A/D bits. No low access occurs until after INVLPG.
        let pde = unsafe { ptr.read_volatile() };
        if pde == 0
            && ctx.paging == Policy::Large
            && let Some(pair) = mmu::section_pair(ram, &ctx.sys, va)
        {
            roots.active_slot().mapped.mark(va);
            unsafe { ptr.write_volatile(entry(pair) | LARGE) };
            ctx.mapping.large += 1;
        } else {
            let page = if pde == 0 || pde & LARGE != 0 {
                if roots.used == SHADOW_TABLES {
                    ctx.mapping.exhausted += 1;
                    roots.reset(&mut ctx.mapping);
                    roots.select(ctx);
                }
                let id = *roots
                    .pool
                    .get(roots.used)
                    .unwrap_or_else(|| crate::stop::<BUG>());
                let page = SHADOW + id as usize * PAGE;
                roots.used += 1;
                ctx.mapping.peak_tables = ctx.mapping.peak_tables.max(roots.used as u64);
                roots.active_slot().mapped.mark(va);
                unsafe { ptr.write_volatile(page as u64 | 3) };
                page
            } else {
                pde as usize & !(PAGE - 1)
            };
            let slot = HIGH + page + (va as usize / PAGE % 512) * 8;
            // SAFETY: the selected leaf is exclusively owned by this root.
            unsafe { (slot as *mut u64).write_volatile(entry(hit)) };
        }
        unsafe { asm!("invlpg [{}]", in(reg) va as u64, options(nostack, preserves_flags)) }
    }
}

#[cfg(not(misa_host))]
pub use runtime::{install, transition};
