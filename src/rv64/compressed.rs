//! Expand RV64C encodings into the integer and floating-point decoders.
//! The caller retains the original length for fallthrough and C.JALR.

const NOP: u32 = 0x13;

fn immediate(op: u32, rd: u32, f: u32, rs: u32, imm: u32) -> u32 {
    imm << 20 | rs << 15 | f << 12 | rd << 7 | op
}

// FLD/FSD share the offset layouts of LD/SD.
fn transfer(f: u32, base: u32, reg: u32, offset: u32) -> u32 {
    let (op, width) = match f & 3 {
        1 => (7, 3),
        width => (3, width),
    };
    if f < 4 {
        immediate(op, reg, width, base, offset)
    } else {
        (offset >> 5) << 25 | reg << 20 | base << 15 | width << 12 | (offset & 31) << 7 | 0x20 | op
    }
}

pub(super) fn expand(half: u16) -> Option<u32> {
    let h = u32::from(half);
    // Move a bit field from the compressed encoding to its immediate position.
    let field = |from: u32, count: u32, to: u32| ((h >> from) & ((1u32 << count) - 1)) << to;
    let rd = h >> 7 & 31;
    let rs2 = h >> 2 & 31;
    let base = 8 + (rd & 7);
    let reg = 8 + (rs2 & 7);
    let f = h >> 13;
    let shamt = field(12, 1, 5) | rs2;
    let imm = (shamt as i32) << 26 >> 26;
    Some(match (h & 3, f) {
        (0, 0) => {
            // ADDI4SPN
            let n = field(7, 4, 6) | field(11, 2, 4) | field(5, 1, 3) | field(6, 1, 2);
            if n == 0 {
                return None;
            }
            immediate(0x13, reg, 0, 2, n)
        }
        (0, 1..=3 | 5..=7) => {
            let offset = field(10, 3, 3)
                | if f & 1 == 0 {
                    field(5, 1, 6) | field(6, 1, 2)
                } else {
                    field(5, 2, 6)
                };
            transfer(f, base, reg, offset)
        }
        (1, 0) if rd == 0 || imm == 0 => NOP,
        (1, 0) => immediate(0x13, rd, 0, rd, imm as u32), // ADDI
        (1, 1) if rd != 0 => immediate(0x1b, rd, 0, rd, imm as u32), // ADDIW
        (1, 2) if rd == 0 => NOP,
        (1, 2) => immediate(0x13, rd, 0, 0, imm as u32), // LI
        (1, 3) if imm == 0 => return None,
        (1, 3) if rd == 2 => {
            // ADDI16SP
            let n =
                field(12, 1, 9) | field(3, 2, 7) | field(5, 1, 6) | field(2, 1, 5) | field(6, 1, 4);
            immediate(0x13, 2, 0, 2, ((n as i32) << 22 >> 22) as u32)
        }
        (1, 3) if rd == 0 => NOP,
        (1, 3) => (imm as u32) << 12 | rd << 7 | 0x37, // LUI
        (1, 4) => match h >> 10 & 3 {
            0 | 1 if shamt == 0 => NOP,
            0 | 1 => immediate(0x13, base, 5, base, shamt | (h & 0x400)), // SRLI, SRAI
            2 => immediate(0x13, base, 7, base, imm as u32),              // ANDI
            _ => {
                let op = match field(12, 1, 2) | field(5, 2, 0) {
                    0 => 0x4000_0033, // SUB
                    1 => 0x4033,      // XOR
                    2 => 0x6033,      // OR
                    3 => 0x7033,      // AND
                    4 => 0x4000_003b, // SUBW
                    5 => 0x3b,        // ADDW
                    _ => return None,
                };
                op | reg << 20 | base << 15 | base << 7
            }
        },
        (1, 5) => {
            // J
            let n = field(12, 1, 11)
                | field(8, 1, 10)
                | field(9, 2, 8)
                | field(6, 1, 7)
                | field(7, 1, 6)
                | field(2, 1, 5)
                | field(11, 1, 4)
                | field(3, 3, 1);
            // Offset bit 11 also supplies all the upper J-immediate bits.
            let sign = if n & 0x800 != 0 { 0x801f_f000 } else { 0 };
            sign | (n & 0x7fe) << 20 | 0x6f
        }
        (1, 6 | 7) => {
            // BEQZ, BNEZ
            let n = field(12, 1, 8)
                | field(5, 2, 6)
                | field(2, 1, 5)
                | field(10, 2, 3)
                | field(3, 2, 1);
            let n = ((n as i32) << 23 >> 23) as u32;
            (n >> 5) << 25 | base << 15 | (f & 1) << 12 | (n & 30) << 7 | (n >> 11 & 1) << 7 | 0x63
        }
        (2, 0) if rd == 0 || shamt == 0 => NOP,
        (2, 0) => immediate(0x13, rd, 1, rd, shamt), // SLLI
        (2, 1..=3) if f == 1 || rd != 0 => {
            // FLDSP may write f0. LWSP and LDSP reserve rd=x0.
            let offset = field(12, 1, 5)
                | if f == 2 {
                    field(2, 2, 6) | field(4, 3, 2)
                } else {
                    field(2, 3, 6) | field(5, 2, 3)
                };
            transfer(f, 2, rd, offset)
        }
        (2, 4) => match (h >> 12 & 1, rd, rs2) {
            (0, 0, 0) => return None,                        // reserved JR x0
            (1, 0, 0) => 0x0010_0073,                        // EBREAK
            (link, _, 0) => immediate(0x67, link, 0, rd, 0), // JR, JALR
            (_, 0, _) => NOP,
            (add, _, _) => rs2 << 20 | (add * rd) << 15 | rd << 7 | 0x33, // MV, ADD
        },
        (2, 5..=7) => {
            let offset = if f == 6 {
                field(7, 2, 6) | field(9, 4, 2)
            } else {
                field(7, 3, 6) | field(10, 3, 3)
            };
            transfer(f, 2, rs2, offset)
        }
        _ => return None, // reserved or a 32-bit prefix
    })
}
