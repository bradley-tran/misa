use super::*;

pub struct Trace {
    pub name: &'static str,
    pub words: Vec<u32>,
    pub input: State,
    pub ram: Vec<u8>,
}

fn initial(n: u32) -> State {
    let mut input = State {
        r: std::array::from_fn(|i| 0x9e37_79b9u32.wrapping_mul(i as u32 + 1)),
        c: 1,
        v: 1,
        ..Default::default()
    };
    input.r[12] = n;
    input
}

fn alu(op: u32, rd: u32, rm: u32) -> u32 {
    op | (rd << 16) | (rd << 12) | rm
}

fn branch(index: usize) -> u32 {
    0x1a00_0000 | ((-2 - index as i32) as u32 & 0xff_ffff) // BNE start
}

pub const CARRY: [u32; 5] = [0xe252_2001, 0x2491_3004, 0x2080_0003, 0x2aff_fffb, STOP];

pub const NAMES: [&str; 10] = [
    "empty",
    "short",
    "chain",
    "independent",
    "high",
    "mixed",
    "conditional",
    "guard",
    "copy",
    "shuffled",
];

pub fn make(name: &'static str, n: u32) -> Trace {
    let mut ram = vec![0u8; RAM_SIZE];
    let mut input = initial(n);
    let mut words = Vec::new();
    match name {
        "empty" => {}
        "short" => words.push(alu(0xe080_0000, 0, 1)),
        "chain" | "high" => {
            let base = if name == "chain" { 0 } else { 4 };
            for _ in 0..8 {
                words.push(alu(0xe080_0000, base, base + 1));
                words.push(alu(0xe020_0000, base + 1, base));
            }
        }
        "independent" | "mixed" => {
            let count = if name == "independent" { 4 } else { 8 };
            for i in 0..16 {
                words.push(alu(0xe080_0000, i % count, 8 + i % 4));
            }
        }
        "conditional" => {
            words.push(0xe31c_0001); // TST r12,#1
            for i in 0..8 {
                words.push(alu(0x0080_0000, i % 4, (i + 1) % 4)); // ADDEQ
                words.push(alu(0x1020_0000, i % 4, (i + 1) % 4)); // EORNE
            }
        }
        "guard" => {
            // The last SUBS borrows. The skipped LDR would touch the guard.
            let count = n - 1;
            let start = RAM_SIZE - count as usize * 4;
            for (i, word) in ram[start..].as_chunks_mut::<4>().0.iter_mut().enumerate() {
                word.copy_from_slice(&(i as u32 + 1).to_le_bytes());
            }
            input.r[..3].copy_from_slice(&[0, start as u32, count]);
            words.extend(CARRY);
        }
        "copy" => {
            // End exactly at the guard. All eight registers are live
            // across refills, including the three volatile mappings.
            let len = n as usize * 4;
            assert!(len <= RAM_SIZE / 2);
            for (i, b) in ram[..len].iter_mut().enumerate() {
                *b = (i ^ (i >> 9)) as u8;
            }
            input.r[0] = 0;
            input.r[1] = (RAM_SIZE - len) as u32;
            words.extend([
                0xe490_7004, // LDR r7,[r0],#4
                0xe026_6007, // EOR r6,r6,r7
                0xe086_6005, // ADD r6,r6,r5
                0xe481_6004, // STR r6,[r1],#4
            ]);
        }
        "shuffled" => {
            let mut pages: Vec<usize> = (0..512).collect();
            let mut seed = 0x8642_1357u32;
            for i in (1..pages.len()).rev() {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                pages.swap(i, seed as usize % (i + 1));
            }
            for (i, &p) in pages.iter().enumerate() {
                let next = pages[(i + 1) % pages.len()] * PAGE;
                ram[p * PAGE..p * PAGE + 4].copy_from_slice(&(next as u32).to_le_bytes());
            }
            input.r[7] = (pages[0] * PAGE) as u32;
            words.extend([0xe597_7000, 0xe085_5007]); // LDR r7,[r7]; ADD r5,r5,r7
        }
        _ => unreachable!(),
    }
    if name != "empty" && name != "guard" {
        words.push(0xe25c_c001); // SUBS r12,r12,#1
        words.push(branch(words.len()));
    }
    if words.last() != Some(&STOP) {
        words.push(STOP);
    }
    Trace {
        name,
        words,
        input,
        ram,
    }
}
