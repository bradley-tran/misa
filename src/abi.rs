//! Shared by the Windows host, generated code and the freestanding runtime.
#![allow(dead_code)]

pub const PAGE: usize = 4096;
pub const HIGH: usize = 1 << 32;
pub const GDT: usize = 0x8000;
pub const IDT: usize = 0x9000;
pub const STATE: usize = 0xa000;
pub const STACK_TOP: usize = 0x1_0000;
pub const RUNTIME: usize = STACK_TOP;
pub const DISPATCH_TABLE: usize = 0x8_0000;
pub const DISPATCH_SLOTS: usize = 4096;
pub const SLOT_SIZE: usize = 16; // u64 key, x64 entry address (zero if vacant)
pub fn dispatch_slot(key: u64) -> usize {
    DISPATCH_TABLE + (key as usize / 4 % DISPATCH_SLOTS) * SLOT_SIZE
}
pub const TLB: usize = 0x9_0000;
pub const TRACKER: usize = 0x9_4000;
// One ELF permission byte per identity-mapped page, outside guest RAM.
pub const FLAT_PERMS: usize = TRACKER + PAGE;
pub const FLAT_PAGES: usize = RAM_SIZE / PAGE;
pub const FLAT_X: u8 = 1;
pub const FLAT_W: u8 = 2;
pub const FLAT_R: u8 = 4;
pub const CODE_CACHE: usize = 0x10_0000;
pub const SHADOW: usize = 0x20_0000;
// One 8-byte x64 leaf entry for each of the 2^20 RV32 virtual pages.
pub const SHADOW_SIZE: usize = (1 << 20) * 8;
pub const SHADOW_TABLES: usize = SHADOW_SIZE / PAGE;
pub const SHADOW_SPAN: usize = PAGE / size_of::<u64>() * PAGE;
pub const RAM: usize = SHADOW + SHADOW_SIZE;
pub const RAM_SIZE: usize = 4 << 20;
// In the order exported by the freestanding runtime's vector table.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Vectors {
    pub dispatch: u64,
    pub handler: u64,
    pub trap: u64,
    pub soft_refill: u64,
    pub full_handler: u64,
    pub clear_shadow: u64,
    pub instruction: u64,
    pub sbi_dispatch: u64,
    pub reuse_dispatch: u64,
    pub legacy_dispatch: u64,
    pub native_dispatch: u64,
    pub legacy_fault: u64,
    pub native_fault: u64,
    pub flat_refill: u64,
    pub exit_trap: u64,
    pub mapped_fault: u64,
    pub mapped_refill: u64,
    pub arm_dispatch: u64,
    pub arm_fault: u64,
    pub arm_refill: u64,
    pub arm_trap: u64,
    pub arm_instruction: u64,
    pub arm_linux_dispatch: u64,
    pub arm_reuse_dispatch: u64,
    pub arm_disk_dispatch: u64,
    pub rv64_fault: u64,
    pub rv64_refill: u64,
    pub rv64_instruction: u64,
    pub rv64_dispatch: u64,
    pub rv64_trap: u64,
    pub rv64_system: u64,
    pub rv64_sbi_dispatch: u64,
    pub rv64_reuse_dispatch: u64,
}

// Common prefix of an execution context. Guest registers and flags follow
// at guest-defined offsets. The key includes any instruction-set mode bits.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Execution {
    pub key: u64,
    pub left: u32,
    pub tlb_mask: u32,
    pub refills: u32,
    pub faults: u32,
    pub fault_va: u32,
    pub fault_kind: u32,
    pub trap: u64,
    pub refill: u64,
    pub leave: u64,
}

pub const READ_FAULT: u32 = 1;
pub const WRITE_FAULT: u32 = 2;
pub const ALIGN_FAULT: u32 = 3;
pub const BLOCK_WORDS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheMode {
    Classic,
    Reuse,
    ArmDisk,
}

// Both reuse configurations append a read-only index and source snapshots
// followed by an executable arena after guest RAM.
// Offsets in the index are relative to their respective arenas, in bytes.
pub const L2_SLOTS: usize = 1 << 16;
pub const L2_INDEX: usize = L2_SLOTS * size_of::<CachedBlock>();
pub const L2_SOURCE: usize = 1 << 20;
pub const L2_CODE: usize = 6 << 20;
pub const L2_SIZE: usize = L2_INDEX + L2_SOURCE + L2_CODE;

#[derive(Clone, Copy)]
pub struct CacheLayout {
    pub ways: usize,
    pub source: usize,
    pub code: usize,
}

impl CacheLayout {
    pub const BASE: Self = Self {
        ways: 1,
        source: L2_SOURCE,
        code: L2_CODE,
    };
    pub const ARM_DISK: Self = Self {
        ways: 4,
        source: 4 << 20,
        code: 24 << 20,
    };

    pub const fn index(self) -> usize {
        L2_INDEX * self.ways
    }

    pub const fn code_offset(self) -> usize {
        self.index() + self.source
    }

    pub const fn size(self) -> usize {
        self.code_offset() + self.code
    }
}

impl CacheMode {
    pub fn layout(self) -> Option<CacheLayout> {
        match self {
            Self::Classic => None,
            Self::Reuse => Some(CacheLayout::BASE),
            Self::ArmDisk => Some(CacheLayout::ARM_DISK),
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CachedBlock {
    pub pc: u32,
    pub code: u32,
    pub source: u32,
    pub bytes: u32, // zero is vacant, including at PC zero
}

impl CachedBlock {
    pub fn slot(pc: u32) -> usize {
        (pc.rotate_right(2).wrapping_mul(0x9e37_79b9) >> 16) as usize
    }

    pub fn matches(&self, pc: u32) -> bool {
        pc & 3 == 0 && self.valid(pc, PAGE, 4, BLOCK_WORDS, CacheLayout::BASE)
    }

    pub fn matches_arm(&self, key: u32, layout: CacheLayout) -> bool {
        if key & 1 != 0 {
            // The last Thumb call may consume a lookahead halfword.
            self.valid(key, 1024, 2, BLOCK_WORDS + 1, layout)
        } else {
            key & 3 == 0 && self.valid(key, 1024, 4, BLOCK_WORDS, layout)
        }
    }

    fn valid(
        &self,
        key: u32,
        span: usize,
        width: usize,
        limit: usize,
        layout: CacheLayout,
    ) -> bool {
        let bytes = self.bytes as usize;
        self.pc == key
            && (width..=limit * width).contains(&bytes)
            && bytes.is_multiple_of(width)
            && (key as usize & !1) % span + bytes <= span
            && self.source & 3 == 0
            && self.source as usize + bytes <= layout.source
            && (self.code as usize) < layout.code
    }
}

// The RV64 direct-mapped index occupies the same 1 MiB as the RV32 one.
// The 20-bit snapshot offset leaves space for the 9-bit byte count and
// both JIT mode bits. A zero length denotes an empty slot, even at PC 0.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Rv64Block {
    pub pc: u64,
    pub code: u32,
    meta: u32,
}

impl Rv64Block {
    pub fn slot(pc: u64) -> usize {
        ((pc >> 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 48) as usize
    }

    fn mode(bare: bool, rvc: bool) -> u32 {
        (u32::from(bare) << 29) | (u32::from(rvc) << 30)
    }

    pub fn new(pc: u64, code: usize, source: usize, bytes: usize, bare: bool, rvc: bool) -> Self {
        assert!(code < L2_CODE && source < L2_SOURCE && bytes <= BLOCK_WORDS * 4);
        let block = Self {
            pc,
            code: code as u32,
            meta: source as u32 | ((bytes as u32) << 20) | Self::mode(bare, rvc),
        };
        assert!(block.matches(pc, bare, rvc));
        block
    }

    pub fn bytes(self) -> usize {
        ((self.meta >> 20) & 511) as usize
    }

    pub fn source(self) -> usize {
        self.meta as usize & (L2_SOURCE - 1)
    }

    pub fn matches(self, pc: u64, bare: bool, rvc: bool) -> bool {
        let width = if rvc { 2 } else { 4 };
        let bytes = self.bytes();
        self.pc == pc
            && self.meta & (7 << 29) == Self::mode(bare, rvc)
            && (pc as usize).is_multiple_of(width)
            && (width..=BLOCK_WORDS * 4).contains(&bytes)
            && bytes.is_multiple_of(width)
            && pc as usize % PAGE + bytes <= PAGE
            && self.source().is_multiple_of(4)
            && self.source() + bytes <= L2_SOURCE
            && (self.code as usize) < L2_CODE
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReuseCounts {
    pub probes: u64,
    pub hits: u64,
    pub changed: u64,
    pub denied: u64,
}

// One bit per x64 leaf table. The summary lets sparse and empty fences
// skip whole groups of 64 tables. This state lives as long as the mappings.
#[repr(C)]
#[derive(Default, Debug, PartialEq, Eq)]
pub struct ShadowTracker {
    words: [u64; SHADOW_TABLES / 64],
    groups: u32,
}

impl ShadowTracker {
    pub fn mark(&mut self, va: u32) {
        let table = va as usize / SHADOW_SPAN;
        let group = table / 64;
        self.words[group] |= 1 << (table % 64);
        self.groups |= 1 << group;
    }

    pub fn drain(&mut self, mut clear: impl FnMut(usize)) {
        let mut groups = core::mem::take(&mut self.groups);
        while groups != 0 {
            let group = groups.trailing_zeros() as usize;
            groups &= groups - 1;
            let mut bits = core::mem::take(&mut self.words[group]);
            while bits != 0 {
                clear(group * 64 + bits.trailing_zeros() as usize);
                bits &= bits - 1;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(misa_host, derive(serde::Serialize, serde::Deserialize))]
pub enum Backend {
    Shadow,
    ShadowFull,
    Tlb64,
    Tlb256,
    Tlb1024,
}

impl Backend {
    pub const ALL: [Self; 4] = [Self::Shadow, Self::Tlb64, Self::Tlb256, Self::Tlb1024];
    pub const BENCH: [Self; 5] = [
        Self::Shadow,
        Self::ShadowFull,
        Self::Tlb64,
        Self::Tlb256,
        Self::Tlb1024,
    ];

    pub const fn is_shadow(self) -> bool {
        matches!(self, Self::Shadow | Self::ShadowFull)
    }

    pub const fn entries(self) -> usize {
        match self {
            Self::Shadow | Self::ShadowFull => 0,
            Self::Tlb64 => 64,
            Self::Tlb256 => 256,
            Self::Tlb1024 => 1024,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Shadow => "shadow",
            Self::ShadowFull => "shadow_full",
            Self::Tlb64 => "tlb64",
            Self::Tlb256 => "tlb256",
            Self::Tlb1024 => "tlb1024",
        }
    }
}

// VPN + 1 leaves zero invalid, even for VA zero. A second tag allows
// the JIT to check write permission with the same single comparison.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Entry {
    pub read: u32,
    pub write: u32,
    pub bias: u64,
}

impl Entry {
    pub fn new(va: u32, pa: usize, writable: bool) -> Self {
        let tag = (va >> 12) + 1;
        Self {
            read: tag,
            write: if writable { tag } else { 0 },
            bias: (HIGH + RAM + pa - va as usize) as u64,
        }
    }
}

const _: () = {
    assert!(size_of::<CachedBlock>() == 16);
    assert!(size_of::<Rv64Block>() * L2_SLOTS == L2_INDEX);
    assert!(L2_SLOTS == 1 << 16 && L2_SOURCE == 1 << 20 && BLOCK_WORDS * 4 < 512);
    assert!(L2_SIZE == 8 << 20);
    assert!(CacheLayout::BASE.size() == L2_SIZE);
    assert!(CacheLayout::ARM_DISK.size() == 32 << 20);
    assert!(size_of::<Entry>() == 16);
    assert!(SLOT_SIZE == 16); // dispatch uses a scale of four on a byte PC
    assert!(DISPATCH_SLOTS.is_power_of_two());
    assert!(DISPATCH_TABLE + DISPATCH_SLOTS * SLOT_SIZE <= TLB);
    assert!(TLB + Backend::Tlb1024.entries() * size_of::<Entry>() <= TRACKER);
    assert!(TRACKER.is_multiple_of(PAGE));
    assert!(TRACKER + size_of::<ShadowTracker>() <= FLAT_PERMS);
    assert!(FLAT_PERMS + FLAT_PAGES <= CODE_CACHE);
    assert!(SHADOW_TABLES == 32 * 64);
    assert!(SHADOW_TABLES * SHADOW_SPAN == HIGH);
};

// Base of the built-in demos and benchmarks.
pub const CODE_VA: u32 = 0x1000;
pub const TRANSLATE: u8 = 0xe0;
pub const BREAK: u8 = 0xe1;
pub const TRAP: u8 = 0xe2;
pub const BUG: u8 = 0xe3;
pub const BUDGET: u8 = 0xe4;
pub const RESULT: u8 = 0xe5;
pub const SBI: u8 = 0xe6;
pub const TIMER_ENABLED: u8 = 0xe7;
pub const TIMER_HANDLED: u8 = 0xeb;
pub const MMIO: u8 = 0xe8;
pub const ARM_EVENT: u8 = 0xe9;
// Resume the interrupted helper after OUT, preserving every live register.
pub const SYNC_MMIO: u8 = 0xea;
pub const PLIC: u32 = 0x3000_0000;
pub const PLIC_SIZE: u32 = 0x20_1000;
pub const VIRTIO: u32 = 0x3040_0000;
pub const SEIE: u32 = 1 << Rv32Config::EXTERNAL_IRQ;
pub const STIE: u32 = 1 << 5;
pub const TM: u32 = 1 << 1;
pub const RESULT_CALL: u32 = 0x4d49_5341;
pub const SIE: u32 = 1 << 1;
pub const SPIE: u32 = 1 << 5;
pub const SPP: u32 = 1 << 8;
pub const SUM: u32 = 1 << 18;
pub const MXR: u32 = 1 << 19;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Break,
    Result(u32),
    Trap,
}

/// Physical platform installed by the host. Keep the partition ABI integer-only.
/// The SBI board supplies BASE, TIME, DBCN, SRST and a supervisor clock.
/// Its optional disk adds the PLIC and virtio-mmio windows together.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(misa_host, derive(serde::Serialize, serde::Deserialize))]
pub struct Rv32Config {
    pub ram_bytes: u32,
    services: u32,
}

impl Default for Rv32Config {
    fn default() -> Self {
        Self {
            ram_bytes: RAM_SIZE as u32,
            services: 0,
        }
    }
}

pub enum Rv32Mmio {
    Plic(u32),
    Block(u32),
}

impl Rv32Config {
    const SBI: u32 = 1;
    const DISK: u32 = 2;
    pub const TIMEBASE: u32 = 10_000_000;
    pub const BLOCK_IRQ: u32 = 1;
    pub const EXTERNAL_IRQ: u32 = 9;

    pub fn sbi(ram_bytes: u32, disk: bool) -> Self {
        Self {
            ram_bytes,
            services: Self::SBI | if disk { Self::DISK } else { 0 },
        }
    }

    pub fn has_sbi(self) -> bool {
        self.services & Self::SBI != 0
    }

    pub fn has_disk(self) -> bool {
        self.services & Self::DISK != 0
    }

    // Test the full Sv32 physical address before narrowing the register offset.
    pub fn mmio(self, pa: usize) -> Option<Rv32Mmio> {
        if !self.has_disk() || pa & 3 != 0 {
            return None;
        }
        if (PLIC as usize..(PLIC + PLIC_SIZE) as usize).contains(&pa) {
            Some(Rv32Mmio::Plic(pa as u32 - PLIC))
        } else if (VIRTIO as usize..VIRTIO as usize + PAGE).contains(&pa) {
            Some(Rv32Mmio::Block(pa as u32 - VIRTIO))
        } else {
            None
        }
    }
}

#[repr(C)]
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(misa_host, derive(serde::Serialize, serde::Deserialize))]
pub struct Cpu {
    pub x: [u32; 32],
    pub pc: u32,
    pub satp: u32,
    pub stvec: u32,
    pub sepc: u32,
    pub scause: u32,
    pub stval: u32,
    pub user: u32, // zero for S, one for U
    pub sstatus: u32,
    pub sscratch: u32,
    pub vector_set: u32,  // writing stvec = 0 installs a valid vector
    pub reservation: u32, // aligned physical byte address + 1, zero if invalid
    pub faults: u32,
    pub refills: u32,
    pub invalidations: u32,
    pub tlb_mask: u32,
    pub full_shadow: u32,
    pub blocks_left: u32,
    pub config: Rv32Config,
    pub host_event: u32,
    pub sie: u32,
    pub scounteren: u32,
    pub time: u64,
    pub deadline: u64,
    pub idle_ticks: u64,
    pub timer_interrupts: u64,
    pub external_interrupts: u64,
    pub external_pending: u32,
    pub mmio_pa: u32,
    pub mmio_word: u32,
    pub sv32_fetch: u32,
    #[cfg_attr(misa_host, serde(skip))]
    pub reuse: ReuseCounts,
    // Delivered instruction, load and store page faults, in scause order.
    pub page_faults: [u64; 3],
}

pub type GuestState = ([u32; 32], [u32; 14], u64, u64);

impl Cpu {
    pub fn ram_bytes(&self) -> usize {
        self.config.ram_bytes as usize
    }

    pub fn sip(&self) -> u32 {
        self.external_pending
            | if self.deadline != u64::MAX && self.time >= self.deadline {
                STIE
            } else {
                0
            }
    }

    // Exclude backend metadata, execution budgets and diagnostic counters.
    pub fn guest_state(&self) -> GuestState {
        (
            self.x,
            [
                self.pc,
                self.satp,
                self.stvec,
                self.sepc,
                self.scause,
                self.stval,
                self.user,
                self.sstatus,
                self.sscratch,
                self.vector_set,
                self.reservation,
                self.sie,
                self.scounteren,
                self.external_pending,
            ],
            self.time,
            self.deadline,
        )
    }
}

pub const BLOCK_LIMIT: u32 = 100_000;
pub const PC: usize = core::mem::offset_of!(Cpu, pc);
pub const LEFT: usize = core::mem::offset_of!(Cpu, blocks_left);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rv64_snapshots_check_the_full_key_profile_and_both_ends() {
        assert!(!Rv64Block::default().matches(0, false, true));
        let pc = 0xffff_ffc0_0000_0002;
        let first = Rv64Block::new(pc, 0, 0, 6, false, true);
        assert!(first.matches(pc, false, true));
        assert!(!first.matches(2, false, true));
        assert!(!first.matches(pc, true, true));
        assert!(!first.matches(pc, false, false));
        let last = Rv64Block::new(0xf00, L2_CODE - 1, L2_SOURCE - 256, 256, true, false);
        assert_eq!((last.bytes(), last.source()), (256, L2_SOURCE - 256));
        assert!(!last.matches(last.pc, true, true));
        for bad in [
            Rv64Block {
                pc: pc + 1,
                ..first
            },
            Rv64Block { pc: 4092, ..first },
            Rv64Block {
                code: L2_CODE as u32,
                ..first
            },
            Rv64Block {
                meta: first.meta | 2,
                ..first
            },
            Rv64Block {
                meta: first.meta | (L2_SOURCE as u32 - 4),
                ..first
            },
            Rv64Block {
                meta: first.meta | (1 << 20),
                ..first
            },
            Rv64Block {
                meta: first.meta | (256 << 20),
                ..first
            },
        ] {
            assert!(!bad.matches(bad.pc, false, true));
        }
    }

    #[test]
    fn cached_blocks_require_the_full_pc_and_bounded_offsets() {
        assert!(!CachedBlock::default().matches(0));
        let first = CachedBlock {
            bytes: 4,
            ..CachedBlock::default()
        };
        assert!(first.matches(0));
        // A 16 KiB stride collides in L1 but need not collide in L2.
        assert_ne!(CachedBlock::slot(0), CachedBlock::slot(0x4000));
        let alias = (1..=1_000_000)
            .map(|i| i * 4)
            .find(|&pc| CachedBlock::slot(pc) == CachedBlock::slot(0))
            .unwrap();
        assert!(!first.matches(alias));
        let last = CachedBlock {
            pc: 0xffff_fffc,
            code: L2_CODE as u32 - 1,
            source: L2_SOURCE as u32 - 4,
            bytes: 4,
        };
        assert!(last.matches(last.pc));
        for invalid in [
            CachedBlock { pc: 2, ..first },
            CachedBlock {
                bytes: 260,
                ..first
            },
            CachedBlock {
                pc: 4092,
                bytes: 8,
                ..first
            },
            CachedBlock { source: 3, ..first },
            CachedBlock {
                source: L2_SOURCE as u32,
                ..first
            },
            CachedBlock {
                code: L2_CODE as u32,
                ..first
            },
        ] {
            assert!(!invalid.matches(invalid.pc));
        }
    }

    #[test]
    fn arm_snapshots_require_mode_alignment_and_one_subpage() {
        let matches = |pc, bytes| {
            CachedBlock {
                pc,
                bytes,
                ..CachedBlock::default()
            }
            .matches_arm(pc, CacheLayout::BASE)
        };
        assert!(matches(0, 256));
        assert!(!matches(0, 258));
        assert!(!matches(2, 4));
        assert!(!matches(1020, 8));
        assert!(matches(1023, 2));
        assert!(!matches(1023, 4));
        assert!(matches(3, 130));
        assert!(!matches(3, 131));
        assert!(!matches(3, 132));
        assert!(!matches(3, 0));
        assert_ne!(CachedBlock::slot(0), CachedBlock::slot(1));
        assert_ne!(CachedBlock::slot(1), CachedBlock::slot(3));
        let arm = CachedBlock {
            bytes: 4,
            ..CachedBlock::default()
        };
        assert!(!arm.matches_arm(1, CacheLayout::BASE));
    }

    #[test]
    fn arm_disk_cache_checks_its_own_arena_bounds() {
        let layout = CacheLayout::ARM_DISK;
        let last = CachedBlock {
            pc: 0,
            bytes: 4,
            source: layout.source as u32 - 4,
            code: layout.code as u32 - 1,
        };
        assert!(last.matches_arm(0, layout));
        assert!(!last.matches_arm(0, CacheLayout::BASE));
        assert!(!last.matches(0));
        assert!(!CachedBlock { bytes: 8, ..last }.matches_arm(0, layout));
        assert!(
            !CachedBlock {
                code: last.code + 1,
                ..last
            }
            .matches_arm(0, layout)
        );
    }

    #[test]
    fn sparse_shadow_tables_are_drained_once() {
        let mut tracker = ShadowTracker::default();
        for table in [2047, 64, 0, 1, 63, 64, 128] {
            tracker.mark((table * SHADOW_SPAN) as u32);
            tracker.mark(((table + 1) * SHADOW_SPAN - 1) as u32);
        }
        let mut cleared = Vec::new();
        tracker.drain(|table| cleared.push(table));
        assert_eq!(cleared, [0, 1, 63, 64, 128, 2047]);
        assert_eq!(tracker, ShadowTracker::default());
        tracker.drain(|_| panic!("empty fence cleared a table"));
    }

    #[test]
    fn every_shadow_table_can_be_reused_after_a_fence() {
        let mut tracker = ShadowTracker::default();
        for _ in 0..2 {
            for table in 0..SHADOW_TABLES {
                tracker.mark((table * SHADOW_SPAN) as u32);
            }
            let mut next = 0;
            tracker.drain(|table| {
                assert_eq!(table, next);
                next += 1;
            });
            assert_eq!(next, SHADOW_TABLES);
            assert_eq!(tracker, ShadowTracker::default());
        }
    }
}
