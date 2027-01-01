//! Deterministic RV64 loops. All guest code and physical tables are built
//! before starting the timer. The block budget stops at a known loop edge.
use super::{Image, PAGE, R, RAM_SIZE, V, W, X};
use crate::sv39::{A, D, MODE, U};

pub const SEED: u32 = 0x4d49_5341;
pub const ROOT_A: u64 = MODE | 3;
pub const ROOT_B: u64 = MODE | 4;
pub const RESET: u64 = 0x2000;
const DATA: usize = 2 << 20;
const UPPER: u64 = 0xffff_ffc0_0000_0000;
const FENCE: u32 = 0x1200_0073;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Empty,
    Arithmetic,
    Sequential,
    Shuffled,
    FirstWrite,
    Sparse,
    Switch,
    Rewrite,
    Read,
    Fence,
}
use Kind::*;

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Empty => "empty",
            Arithmetic => "arithmetic",
            Sequential => "sequential",
            Shuffled => "shuffled",
            FirstWrite => "first_write",
            Sparse => "sparse",
            Switch => "switch",
            Rewrite => "rewrite",
            Read => "csr_read",
            Fence => "sfence",
        }
    }
    pub fn transition(self) -> bool {
        matches!(self, Switch | Rewrite | Read | Fence)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Case {
    pub kind: Kind,
    pub user: bool,
    pub leaf_kib: usize,
    pub pages: usize,
    pub stride: usize,
    pub loads: usize,
}

pub fn cases(quick: bool) -> Vec<Case> {
    let mut cases = Vec::new();
    let base = Case {
        kind: Empty,
        user: false,
        leaf_kib: 0,
        pages: 0,
        stride: 0,
        loads: 0,
    };
    cases.push(base);
    cases.push(Case {
        kind: Arithmetic,
        ..base
    });
    for user in [true, false] {
        for leaf_kib in [4, 2048, 1048576] {
            for kind in [Sequential, Shuffled, FirstWrite] {
                if !quick || kind != Shuffled || leaf_kib == 2048 {
                    cases.push(Case {
                        kind,
                        user,
                        leaf_kib,
                        pages: 512,
                        ..base
                    });
                }
            }
        }
    }
    // The 512-page case above is the last distinct 4 KiB data frame.
    for pages in [1, 64, 65, 256, 257, 1024, 1025] {
        if !quick || matches!(pages, 65 | 1025) {
            cases.push(Case {
                kind: Sequential,
                user: true,
                leaf_kib: 4,
                pages,
                ..base
            });
        }
    }
    for stride in [512, 513] {
        for pages in [64, 512, 1024, 2043, 2044, 2048] {
            if !quick || matches!(pages, 64 | 2044) {
                cases.push(Case {
                    kind: Sparse,
                    leaf_kib: 2048,
                    pages,
                    stride,
                    ..base
                });
            }
        }
    }
    for kind in [Switch, Rewrite, Read, Fence] {
        for loads in [1, 64, 512] {
            if !quick || loads == 1 {
                cases.push(Case {
                    kind,
                    leaf_kib: 2048,
                    loads,
                    pages: 1,
                    ..base
                });
            }
        }
    }
    cases
}

pub struct Program {
    pub case: Case,
    pub image: Image,
    pub regs: [u64; 32],
    pub sum: u64,
    pub leaves: Vec<usize>,
}

fn put(ram: &mut [u64], addr: usize, words: &[u32]) {
    let bytes = object::pod::bytes_of_slice(words);
    object::pod::bytes_of_slice_mut(ram)[addr..addr + bytes.len()].copy_from_slice(bytes);
}

// Encode only backwards, word-aligned jumps within the tiny loops.
fn back(words: u32) -> u32 {
    let d = 0u32.wrapping_sub(4 * words);
    (d & 0x100000) << 11 | (d & 0x7fe) << 20 | (d & 0x800) << 9 | (d & 0xff000) | 0x6f
}

fn bne(a: u32, b: u32, words: u32) -> u32 {
    let d = 0u32.wrapping_sub(4 * words);
    (d & 0x1000) << 19
        | (d & 0x7e0) << 20
        | b << 20
        | a << 15
        | (d & 0x1e) << 7
        | (d & 0x800) >> 4
        | 0x1063
}

fn link(pa: usize) -> u64 {
    (pa >> 2) as u64 | V
}

impl Program {
    pub fn new(case: Case) -> Self {
        let Case {
            kind,
            user,
            pages,
            leaf_kib,
            stride,
            loads,
        } = case;
        let mut ram = vec![0; RAM_SIZE / 8];
        let mut x = [0; 32];
        let half = if user { 0 } else { UPPER };
        let entry = half + 0x4000_1000;
        let root = 3 * 512;
        let code = V | R | X | A | if user { U } else { 0 };
        ram[root] = V | R | X | A; // S-mode reset page
        ram[root + ((entry >> 30) & 511) as usize] = code;
        put(&mut ram, RESET as usize, &[FENCE]);
        let origin = half + (4u64 << 30);
        let top = root + ((origin >> 30) & 511) as usize;
        let flags = R | W | if user { U } else { 0 };
        let mut leaves = Vec::new();
        let mut sum = 0;
        let words = match kind {
            Empty | Arithmetic => vec![0x0016_0613, back(1)], // addi a2,a2,1
            Switch | Rewrite | Read | Fence => {
                // A and B share code. Their data PDEs select distinct frames.
                ram.copy_within(root..root + 512, root + 512);
                for (i, value) in [17, 43].into_iter().enumerate() {
                    ram[top + i * 512] = link((5 + i) * PAGE);
                    ram[(5 + i) * 512] = link(i * DATA) | R;
                    ram[(i * DATA + DATA / 2) / 8] = value;
                }
                x[10] = origin + (DATA / 2) as u64;
                x[13] = if kind == Switch { ROOT_B } else { ROOT_A };
                x[14] = x[13] ^ ROOT_A;
                x[15] = loads as u64;
                sum = if kind == Switch { 30 } else { 17 }; // mean over an A/B pair
                vec![
                    match kind {
                        Read => 0x1800_2073, // csrrs zero,satp,zero
                        Fence => FENCE,
                        _ => 0x1806_9073, // csrw satp,a3
                    },
                    0x0007_8593, // mv a1,a5
                    0x0005_3803, // ld a6,0(a0)
                    0x0106_0633, // add a2,a2,a6
                    0xfff5_8593, // addi a1,a1,-1
                    bne(11, 0, 3),
                    0x00e6_c6b3, // xor a3,a3,a4
                    back(7),
                ]
            }
            Sparse => {
                // Each visited region aliases the same 2 MiB. A stride of
                // 513 pages spreads the VPNs over every software TLB slot.
                let step = stride * PAGE;
                for i in 0..pages {
                    let offset = i * step;
                    let dir = 5 + (offset >> 30);
                    ram[top + (offset >> 30)] = link(dir * PAGE);
                    let slot = dir * 512 + ((offset >> 21) & 511);
                    ram[slot] = link(DATA) | R;
                    leaves.push(slot);
                    let value = 1 + (offset % DATA / PAGE) as u64;
                    ram[(DATA + offset % DATA) / 8] = value;
                    sum += value;
                }
                x[10] = origin;
                x[13] = step as u64;
                x[14] = origin + (pages * step) as u64;
                x[15] = origin;
                vec![
                    0x0005_3583,
                    0x00b6_0633,
                    0x00d5_0533,
                    bne(10, 14, 3),
                    0x0007_8513,
                    back(5),
                ] // load, add, advance, loop, reset
            }
            Sequential | Shuffled | FirstWrite => {
                // Use the same physical frames and virtual addresses for
                // each leaf size. The upper 2 MiB of RAM is all data.
                let data = origin + DATA as u64;
                if leaf_kib == 1048576 {
                    ram[top] = V | flags;
                    leaves.push(top);
                } else {
                    ram[top] = link(5 * PAGE);
                    if leaf_kib == 2048 {
                        ram[5 * 512 + 1] = link(DATA) | flags;
                        leaves.push(5 * 512 + 1);
                    } else {
                        for i in 0..pages {
                            let table = 6 + i / 512;
                            ram[5 * 512 + 1 + i / 512] = link(table * PAGE);
                            let slot = table * 512 + i % 512;
                            ram[slot] = link(DATA + i % 512 * PAGE) | flags;
                            leaves.push(slot);
                        }
                    }
                }
                let mut order: Vec<_> = (0..pages).collect();
                if kind == Shuffled {
                    let mut seed = SEED;
                    for i in (1..pages).rev() {
                        seed ^= seed << 13;
                        seed ^= seed >> 17;
                        seed ^= seed << 5;
                        order.swap(i, seed as usize % (i + 1));
                    }
                }
                // Distinct words in aliased frames hold independent links.
                let word = |i: usize| i / 512 * 16;
                for (n, &i) in order.iter().enumerate() {
                    let next = order[(n + 1) % pages];
                    let va = data + (next * PAGE + word(next)) as u64;
                    ram[(DATA + i % 512 * PAGE + word(i)) / 8] = va;
                    sum = sum.wrapping_add(va);
                }
                x[10] = data;
                let mut code = vec![0x0005_3583]; // ld a1,0(a0)
                if kind == FirstWrite {
                    code.push(0x00b5_3423); // sd a1,8(a0)
                }
                code.extend([0x00b6_0633, 0x0005_8513]); // sum and follow link
                code.push(back(code.len() as u32));
                code
            }
        };
        put(&mut ram, PAGE, &words);
        Self {
            case,
            image: Image {
                entry,
                rvc: false,
                supervisor: true,
                ram,
            },
            regs: x,
            sum,
            leaves,
        }
    }

    pub fn verify_data(&self, bytes: &[u8]) -> Result<(), String> {
        let read =
            |slot: usize| u64::from_le_bytes(bytes[slot * 8..slot * 8 + 8].try_into().unwrap());
        let dirty = self.case.kind == FirstWrite;
        for &slot in &self.leaves {
            let expected = self.image.ram[slot] | A | if dirty { D } else { 0 };
            if read(slot) != expected {
                return Err(format!(
                    "PTE at PA {:#x}: expected {expected:#x}, got {:#x}",
                    slot * 8,
                    read(slot)
                ));
            }
        }
        if dirty {
            for page in 0..self.case.pages {
                let slot = (DATA + page * PAGE) / 8;
                if read(slot + 1) != self.image.ram[slot] {
                    return Err(format!("wrong store on page {page}"));
                }
            }
        }
        Ok(())
    }
}
