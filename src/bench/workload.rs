//! Small RV32 loops. All address sequences and checks are built by the
//! host before timing. A traversal needs no auxiliary guest index loads.
use crate::{
    abi::{Backend, CODE_VA, Cpu, PAGE, RAM_SIZE, SHADOW_SPAN, SHADOW_TABLES},
    machine::{CODE_PT, DATA, DATA_PT, DATA_VA, OTHER, ROOT, pte},
    sv32::{A, D, R, W},
};

pub const SEED: u32 = 0x4d49_5341;
pub const REMAPS: u32 = 16;
pub const SWEEP_PASSES: u32 = 16;
pub const WARM_STEPS: u32 = 65_536;
const CONTROL_STEPS: u32 = 64;
const EBREAK: u32 = 0x0010_0073;
const FENCE: u32 = 0x1200_0073;
const LOAD: u32 = 0x0005_2603; // lw a2,0(a0)
const SUM: u32 = 0x00c6_86b3; // add a3,a3,a2
const DEC: u32 = 0xfff5_8593; // addi a1,a1,-1

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Sequential,
    Random,
    FirstWrite,
    Remap,
    PopulatedFence,
    RefillFence,
    Clear,
    Fence,
    Loop,
    Empty,
}
use Kind::*;

impl Kind {
    pub fn sweep(self) -> bool {
        matches!(self, PopulatedFence | RefillFence)
    }

    pub fn name(self) -> &'static str {
        match self {
            Sequential => "sequential",
            Random => "random",
            FirstWrite => "first_write",
            Remap => "remap",
            PopulatedFence => "populated_fence",
            RefillFence => "refill_fence",
            Clear => "clear",
            Fence => "fence",
            Loop => "loop",
            Empty => "empty",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Case {
    pub kind: Kind,
    pub pages: u32,
    pub reuse: u32,
}

pub fn cases(quick: bool) -> Vec<Case> {
    let mut cases = vec![];
    for kind in [Empty, Loop, Clear, Fence] {
        cases.push(Case {
            kind,
            pages: 0,
            reuse: 0,
        });
    }
    let sizes: &[u32] = if quick {
        &[1, 65, 257]
    } else {
        &[1, 32, 64, 65, 128, 256, 257, 512, 960]
    };
    let passes: &[u32] = if quick {
        &[1, 16]
    } else {
        &[1, 4, 16, 64, 256, 1024, 4096]
    };
    for kind in [Sequential, Random, FirstWrite] {
        for &pages in sizes {
            for &reuse in passes {
                cases.push(Case { kind, pages, reuse });
            }
        }
    }
    let intervals: &[u32] = if quick {
        &[1, 256]
    } else {
        &[1, 16, 256, 4096, 65536, 1048576]
    };
    for &reuse in intervals {
        cases.push(Case {
            kind: Remap,
            pages: 1,
            reuse,
        });
    }
    let tables: &[u32] = if quick {
        &[1, 64, 2048]
    } else {
        &[1, 2, 16, 64, 256, 1024, 2048]
    };
    for (kind, reuse) in [(PopulatedFence, 1), (RefillFence, SWEEP_PASSES)] {
        for &pages in tables {
            cases.push(Case { kind, pages, reuse });
        }
    }
    cases
}

// a5 is a 2 MiB stride. The final addition wraps to zero at 2,048 tables.
fn populate_loop() -> [u32; 5] {
    [LOAD, SUM, 0x00f5_0533, DEC, bnez(11, 4)] // add a0,a0,a5
}

fn bnez(register: u32, back_words: usize) -> u32 {
    let d = 0u32.wrapping_sub(4 * back_words as u32);
    (d & 0x1000) << 19
        | (d & 0x7e0) << 20
        | register << 15
        | (d & 0x1e) << 7
        | (d & 0x800) >> 4
        | 0x1063
}

// Deterministic Fisher-Yates with xorshift32. The same single cycle is
// traversed from page zero on every pass, including across phase boundaries.
fn ring(pages: usize, random: bool) -> Vec<u32> {
    assert!(DATA + pages * PAGE <= RAM_SIZE && pages <= PAGE / 4);
    let mut order: Vec<_> = (0..pages).collect();
    if random {
        let mut seed = SEED;
        for i in (1..pages).rev() {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            order.swap(i, seed as usize % (i + 1));
        }
    }
    let mut links = vec![0; pages];
    for i in 0..pages {
        links[order[i]] = (DATA_VA + order[(i + 1) % pages] * PAGE) as u32;
    }
    links
}

pub struct Program {
    pub case: Case,
    pub words: Vec<u32>,
    pub starts: Vec<usize>,
    end_pc: u32,
    links: Vec<u32>,
}

impl Program {
    pub fn new(case: Case) -> Self {
        let mut starts = vec![0];
        let mut words = vec![];
        let mut links = vec![];
        match case.kind {
            Sequential | Random | FirstWrite => {
                links = ring(case.pages as usize, case.kind == Random);
                words.push(LOAD);
                if case.kind == FirstWrite {
                    words.push(0x00c5_2223); // sw a2,4(a0)
                }
                words.extend([SUM, 0x0006_0513, DEC]); // mv a0,a2
                words.push(bnez(11, words.len()));
            }
            Remap => {
                words.extend([
                    0x0107_a023, // sw x16,0(x15) through the leaf table alias
                    FENCE,
                    0x0007_0593, // mv a1,a4 (loads per mapping)
                    LOAD,
                    SUM,
                    DEC,
                    bnez(11, 3),
                    0x0008_0993, // mv x19,x16
                    0x0008_8813, // mv x16,x17
                    0x0009_8893, // mv x17,x19
                    0xfff9_0913, // addi x18,x18,-1
                    bnez(18, 11),
                ]);
                starts.extend([3, 7]);
            }
            PopulatedFence => words.push(FENCE),
            RefillFence => {
                words.extend([0x0000_0513, 0x0007_0593]); // a0 = 0, a1 = a4
                words.extend(populate_loop());
                words.extend([FENCE, 0xfff9_0913, bnez(18, 9)]); // --x18
                starts.extend([2, 7]);
            }
            Clear | Fence | Loop => {
                if case.kind == Fence {
                    words.push(FENCE);
                }
                words.push(DEC);
                words.push(bnez(11, words.len()));
            }
            Empty => {}
        }
        // Only a loop-ending branch requires a separate terminal block.
        let end_pc = CODE_VA + 4 * words.len() as u32;
        if !matches!(case.kind, Empty | PopulatedFence) {
            starts.push(words.len());
        }
        words.push(EBREAK);
        if case.kind == PopulatedFence {
            // Separately cached population loop for the single-fence timer.
            words.extend(populate_loop());
            words.push(EBREAK);
        } else if case.pages > 0 {
            // Separate entry for the untimed reset after touching all GPAs.
            words.extend([FENCE, EBREAK]);
        }
        Self {
            case,
            words,
            starts,
            end_pc,
            links,
        }
    }

    pub fn end_pc(&self) -> u32 {
        self.end_pc
    }

    pub fn population_pcs(&self) -> [u32; 2] {
        debug_assert_eq!(self.case.kind, PopulatedFence);
        [
            self.end_pc() + 4,
            CODE_VA + 4 * (self.words.len() as u32 - 1),
        ]
    }

    pub fn setup(&self, ram: &mut [u32]) {
        for (page, &next) in self.links.iter().enumerate() {
            let pa = DATA + page * PAGE;
            ram[DATA_PT / 4 + page] = pte(pa, R | W);
            ram[pa / 4] = next;
            ram[pa / 4 + 1] = 0;
        }
        if self.case.kind == Remap {
            ram[DATA_PT / 4] = pte(DATA, R | W);
            ram[DATA_PT / 4 + 2] = pte(DATA_PT, R | W);
        }
        if self.case.kind.sweep() {
            // Root 0 keeps the code mapping at 0x1000. All other used
            // roots share one L0 table. The two slots per root alias the
            // same read-only word, so even the full 4 GiB sweep fits.
            for root in 1..self.case.pages.div_ceil(2) as usize {
                ram[ROOT / 4 + root] = pte(DATA_PT, 0);
            }
            for table in [CODE_PT, DATA_PT] {
                for slot in [0, 512] {
                    ram[table / 4 + slot] = pte(OTHER, R);
                }
            }
        }
    }

    pub fn prepare(&self, cpu: &mut Cpu, batch: Batch) {
        cpu.blocks_left = batch.blocks;
        cpu.x[10] = DATA_VA as u32;
        cpu.x[11] = batch.steps;
        if self.case.kind == Remap {
            cpu.x[14] = batch.steps / REMAPS;
            cpu.x[15] = (DATA_VA + 2 * PAGE) as u32;
            cpu.x[16] = pte(OTHER, R | W);
            cpu.x[17] = pte(DATA, R | W);
            cpu.x[18] = REMAPS;
        } else if self.case.kind == RefillFence {
            cpu.x[14] = self.case.pages;
            cpu.x[15] = SHADOW_SPAN as u32;
            cpu.x[18] = batch.steps;
        } else if self.case.kind == PopulatedFence {
            cpu.x[11] = 0;
        }
    }

    pub fn verify(
        &self,
        cpu: &Cpu,
        ram: &[u32],
        backend: Backend,
        batch: Batch,
    ) -> Result<(), String> {
        let kind = self.case.kind;
        let leaf = &ram[DATA_PT / 4..];
        let mut sum = 0;
        let mut fences = 0;
        let mut refills = 0;
        let mut final_address = DATA_VA as u32;
        match kind {
            Sequential | Random | FirstWrite => {
                let dirty = kind == FirstWrite;
                for (page, &next) in self.links.iter().enumerate() {
                    let pa = DATA + page * PAGE;
                    if leaf[page] != pte(pa, R | W | A | if dirty { D } else { 0 })
                        || ram[pa / 4] != next
                        || ram[pa / 4 + 1] != if dirty { next } else { 0 }
                    {
                        return Err(format!("guest data or A/D mismatch on page {page}"));
                    }
                }
                let n = self.case.pages;
                let passes = batch.steps / n;
                sum = self
                    .links
                    .iter()
                    .copied()
                    .fold(0u32, u32::wrapping_add)
                    .wrapping_mul(passes);
                // In a cyclic traversal every page sharing its slot with
                // another page misses once on every subsequent pass.
                let conflicts = if backend.is_shadow() {
                    0
                } else {
                    (2 * n.saturating_sub(backend.entries() as u32)).min(n)
                };
                let first = u32::from(!batch.warm);
                refills = first * n * (1 + dirty as u32) + (passes - first) * conflicts;
            }
            Remap => {
                if leaf[0] != pte(DATA, R | W | A)
                    || leaf[2] != pte(DATA_PT, R | W | A | D)
                    || cpu.x[18] != 0
                    || cpu.x[12] != 0
                    || ram[DATA / 4] != 0
                    || ram[OTHER / 4] != 42
                {
                    return Err("remap state mismatch".into());
                }
                sum = 42 * (batch.steps / 2);
                fences = REMAPS;
                refills = REMAPS * 2; // alias store and first load after each fence
            }
            PopulatedFence | RefillFence => {
                // The first four VAs cover every possible shared leaf slot.
                for i in 0..self.case.pages.min(4) as usize {
                    let table = if i < 2 { CODE_PT } else { DATA_PT };
                    if ram[table / 4 + (i % 2) * 512] != pte(OTHER, R | A) {
                        return Err("sweep leaf PTE mismatch".into());
                    }
                }
                if ram[OTHER / 4] != 42 || cpu.x[18] != 0 {
                    return Err("sweep state mismatch".into());
                }
                fences = batch.steps;
                refills = batch.accesses;
                sum = 42 * batch.accesses;
                if kind == RefillFence {
                    final_address = self.case.pages.wrapping_mul(SHADOW_SPAN as u32);
                }
            }
            Fence => fences = batch.steps,
            Clear | Loop | Empty => {}
        }
        let faults = if backend.is_shadow() { refills } else { 0 };
        if cpu.pc != self.end_pc()
            || cpu.scause != 0
            || cpu.blocks_left != 0
            || cpu.x[10] != final_address
            || cpu.x[11] != 0
            || cpu.x[13] != sum
            || cpu.refills != refills
            || cpu.faults != faults
            || cpu.invalidations != fences
        {
            return Err(format!(
                "expected sum {sum}, {refills} refills, {faults} faults, {fences} fences, got {cpu:#x?}"
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Batch {
    pub warm: bool,
    pub steps: u32,
    pub accesses: u32,
    pub pte_stores: u32,
    pub blocks: u32,
}

impl Case {
    pub fn batch(self, warm: bool) -> Result<Batch, String> {
        if self.kind.sweep() && !(1..=SHADOW_TABLES as u32).contains(&self.pages) {
            return Err("invalid sweep size".into());
        }
        let (steps, accesses, pte_stores) = match self.kind {
            Sequential | Random | FirstWrite => {
                let passes = if warm {
                    WARM_STEPS.div_ceil(self.pages)
                } else {
                    self.reuse
                };
                let steps = self
                    .pages
                    .checked_mul(passes)
                    .ok_or("traversal too large")?;
                let accesses = steps
                    .checked_mul(if self.kind == FirstWrite { 2 } else { 1 })
                    .ok_or("access count overflow")?;
                (steps, accesses, 0)
            }
            Remap => {
                let steps = REMAPS
                    .checked_mul(self.reuse)
                    .ok_or("remap loop too large")?;
                (steps, steps, REMAPS)
            }
            PopulatedFence => (1, 0, 0),
            RefillFence => {
                if !(1..=SWEEP_PASSES).contains(&self.reuse) {
                    return Err("invalid sweep pass count".into());
                }
                (self.reuse, self.reuse * self.pages, 0)
            }
            Clear | Fence | Loop => (CONTROL_STEPS, 0, 0),
            Empty => (0, 0, 0),
        };
        let blocks = match self.kind {
            PopulatedFence => 1, // SFENCE.VMA and EBREAK share a block
            RefillFence => accesses + steps + 1,
            _ => steps
                .checked_add(pte_stores + 1)
                .ok_or("block budget overflow")?,
        };
        Ok(Batch {
            warm,
            steps,
            accesses,
            pte_stores,
            blocks,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeded_traversals_are_single_cycles() {
        for pages in [1, 32, 65, 257, 960] {
            let links = ring(pages, true);
            assert_eq!(links, ring(pages, true));
            if pages > 1 {
                assert_ne!(links, ring(pages, false));
            }
            let mut seen = vec![false; pages];
            let mut index = 0;
            for _ in 0..pages {
                assert!(!seen[index]);
                seen[index] = true;
                index = (links[index] as usize - DATA_VA) / PAGE;
            }
            assert_eq!(index, 0);
        }
    }

    #[test]
    fn phase_counts_and_checked_budgets() {
        let all = cases(false);
        assert_eq!(all.len(), 213);
        assert_eq!(cases(true).len(), 30);
        for c in all {
            let cold = c.batch(false).unwrap();
            let warm = c.batch(true).unwrap();
            match c.kind {
                Sequential | Random | FirstWrite => {
                    assert_eq!(cold.steps, c.pages * c.reuse);
                    assert_eq!(
                        cold.accesses,
                        cold.steps * if c.kind == FirstWrite { 2 } else { 1 }
                    );
                    assert!(warm.steps >= WARM_STEPS && warm.steps.is_multiple_of(c.pages));
                    assert_eq!(warm.blocks, warm.steps + 1);
                }
                Remap => {
                    assert_eq!(cold.accesses, REMAPS * c.reuse);
                    assert_eq!(cold.pte_stores, REMAPS);
                    assert_eq!(cold.blocks, cold.accesses + REMAPS + 1);
                }
                PopulatedFence => assert_eq!((cold.blocks, cold.steps, cold.accesses), (1, 1, 0)),
                RefillFence => {
                    assert_eq!(cold.accesses, c.pages * SWEEP_PASSES);
                    assert_eq!(warm.blocks, cold.accesses + SWEEP_PASSES + 1);
                }
                _ => assert_eq!(cold.accesses, 0),
            }
        }
        let oversized = Case {
            kind: FirstWrite,
            pages: 960,
            reuse: u32::MAX,
        };
        assert!(oversized.batch(false).is_err());
    }
}
