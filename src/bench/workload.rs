//! Small RV32 loops. All address sequences and checks are built by the
//! host before timing. A traversal needs no auxiliary guest index loads.
use crate::{
    abi::{Backend, CODE_VA, Cpu, PAGE, RAM_SIZE},
    machine::{DATA, DATA_PT, DATA_VA, OTHER, pte},
    sv32::{A, D, R, W},
};

pub const SEED: u32 = 0x4d49_5341;
pub const REMAPS: u32 = 16;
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
    Clear,
    Fence,
    Loop,
    Empty,
}
use Kind::*;

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Sequential => "sequential",
            Random => "random",
            FirstWrite => "first_write",
            Remap => "remap",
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
    cases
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
            Clear | Fence | Loop => {
                if case.kind == Fence {
                    words.push(FENCE);
                }
                words.push(DEC);
                words.push(bnez(11, words.len()));
            }
            Empty => {}
        }
        if !words.is_empty() {
            starts.push(words.len());
        }
        words.push(EBREAK);
        if case.pages > 0 {
            // Separate entry for the untimed reset after touching all GPAs.
            words.extend([FENCE, EBREAK]);
        }
        Self {
            case,
            words,
            starts,
            links,
        }
    }

    pub fn end_pc(&self) -> u32 {
        CODE_VA + 4 * *self.starts.last().unwrap() as u32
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
                let conflicts = if backend == Backend::Shadow {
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
            Fence => fences = batch.steps,
            Clear | Loop | Empty => {}
        }
        let faults = if backend == Backend::Shadow {
            refills
        } else {
            0
        };
        if cpu.pc != self.end_pc()
            || cpu.scause != 0
            || cpu.blocks_left != 0
            || cpu.x[10] != DATA_VA as u32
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
            Clear | Fence | Loop => (CONTROL_STEPS, 0, 0),
            Empty => (0, 0, 0),
        };
        let blocks = steps
            .checked_add(pte_stores + 1)
            .ok_or("block budget overflow")?;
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
        assert_eq!(all.len(), 199);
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
