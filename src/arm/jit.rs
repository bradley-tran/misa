//! A32 translation. Each instruction either completes or leaves its own PC
//! in the execution key. Only the trace harness treats BKPT as success.
use super::*;

// Skip the entire instruction, including address checks and writeback.
// N, Z, C and V are always individual bytes containing 0 or 1.
fn predicate(code: &mut Code, cond: u32) -> Option<usize> {
    let skip = match cond >> 1 {
        0..=3 => {
            let flag = [Z, C, N, V][cond as usize / 2];
            code.emit(&[0x41, 0x80, 0x7f, flag, 0]); // cmp byte [r15+flag],0
            4 // JE
        }
        4 => {
            code.emit(&[0x41, 0x8a, 0x47, C, 0x41, 0x3a, 0x47, Z]); // HI if C > Z
            6 // JBE
        }
        5 | 6 => {
            code.emit(&[0x41, 0x8a, 0x47, N, 0x41, 0x32, 0x47, V]); // N ^ V
            if cond >= 12 {
                code.emit(&[0x41, 0x0a, 0x47, Z]); // GT if !(N ^ V | Z)
            }
            5 // JNE
        }
        _ => return None,
    };
    Some(code.jcc(skip ^ (cond as u8 & 1)))
}

fn set_flag(code: &mut Code, flag: u8, cc: u8) {
    code.emit(&[0x41, 0x0f, 0x90 | cc, 0x47, flag]);
}

// ECX holds operand 2. ARM's zero shift encodings do not all mean zero.
// Save the shifter carry before a logical operation overwrites the x64 flags.
fn shift(code: &mut Code, word: u32, carry: bool) {
    let amount = (word >> 7 & 31) as u8;
    let kind = (word >> 5 & 3) as usize;
    match (kind, amount) {
        (0, 0) => return,
        (1, 0) => {
            code.emit(&[0xc1, 0xe1, 1]); // LSR #32: CF = old bit 31
            code.emit(&[0xb9]);
            code.imm(0);
        }
        (2, 0) => {
            code.emit(&[0xc1, 0xf9, 31, 0xd1, 0xf9]); // ASR #32
        }
        (3, 0) => {
            // RRX: compare C with 1, invert CF, then rotate through carry.
            code.emit(&[0x41, 0x80, 0x7f, C, 1, 0xf5, 0xd1, 0xd9]);
        }
        _ => code.emit(&[0xc1, [0xe1, 0xe9, 0xf9, 0xc9][kind], amount]),
    }
    if carry {
        set_flag(code, C, 2);
    }
}

fn alu(code: &mut Code, plan: &Plan, w: u32) -> bool {
    let op = w >> 21 & 15;
    let rn = (w >> 16 & 15) as usize;
    let rd = (w >> 12 & 15) as usize;
    let rm = (w & 15) as usize;
    let flags = w & (1 << 20) != 0;
    let immediate = w & (1 << 25) != 0;
    let test = matches!(op, 8 | 10);
    if !matches!(op, 0 | 1 | 2 | 4 | 8 | 10 | 12..=15)
        || rn == 15
        || rd == 15
        || (test && (!flags || rd != 0))
        || (matches!(op, 13 | 15) && rn != 0)
        || (!immediate && (w & 16 != 0 || rm == 15))
    {
        return false;
    }
    if !matches!(op, 13 | 15) {
        plan.read(code, Ax, reg(rn));
    }
    let arithmetic = matches!(op, 2 | 4 | 10);
    let shifter_carry = flags && !arithmetic;
    // Retain the compact encodings used in the original trace measurements.
    if immediate && w & 4095 == 1 && op == 2 {
        code.emit(&[0x83, 0xe8, 1]); // SUB #1
    } else if immediate && w & 4095 == 1 && op == 8 {
        code.emit(&[0xa8, 1, 0x41, 0x0f, 0x94, 0x47, Z, 0x41, 0xc6, 0x47, N, 0]);
        return true;
    } else {
        if immediate {
            let rotation = (w >> 8 & 15) * 2;
            let value = (w & 255).rotate_right(rotation);
            code.emit(&[0xb9]);
            code.imm(value);
            if shifter_carry && rotation != 0 {
                code.emit(&[0x41, 0xc6, 0x47, C, (value >> 31) as u8]);
            }
        } else {
            plan.read(code, Cx, reg(rm));
            shift(code, w, shifter_carry);
        }
        match op {
            0 | 8 => code.emit(&[0x21, 0xc8]),  // AND, TST
            1 => code.emit(&[0x31, 0xc8]),      // EOR
            2 | 10 => code.emit(&[0x29, 0xc8]), // SUB, CMP
            4 => code.emit(&[0x01, 0xc8]),      // ADD
            12 => code.emit(&[0x09, 0xc8]),     // ORR
            13 | 15 => {
                code.emit(&[0x89, 0xc8]); // MOV
                if op == 15 {
                    code.emit(&[0xf7, 0xd0]);
                } // MVN
                if flags {
                    code.emit(&[0x85, 0xc0]);
                }
            }
            14 => code.emit(&[0xf7, 0xd1, 0x21, 0xc8]), // BIC
            _ => unreachable!(),
        }
    }
    if !test {
        plan.write(code, reg(rd), Ax);
    }
    if flags {
        set_flag(code, N, 8);
        set_flag(code, Z, 4);
        if arithmetic {
            set_flag(code, C, if op == 4 { 2 } else { 3 }); // no borrow on SUB
            set_flag(code, V, 0);
        }
    }
    true
}

// Register offsets use simple indexing. With immediate writeback, recompute
// the adjusted base after the access so a fault never changes a guest register.
fn transfer(code: &mut Code, plan: &Plan, backend: Backend, pc: u32, w: u32) -> bool {
    let rn = (w >> 16 & 15) as usize;
    let rd = (w >> 12 & 15) as usize;
    let rm = (w & 15) as usize;
    let indexed = w & (1 << 25) != 0;
    let pre = w & (1 << 24) != 0;
    let up = w & (1 << 23) != 0;
    let byte = w & (1 << 22) != 0;
    let update = w & (1 << 21) != 0;
    let store = w & (1 << 20) == 0;
    let writeback = !pre || update;
    if rd == 15
        || (!pre && update)
        || (writeback && rd == rn)
        || (rn == 15 && (writeback || store || indexed))
        || (indexed && (writeback || rm == 15 || w & 0xff0 != 0))
    {
        return false;
    }

    plan.key32(code, pc);
    if rn == 15 {
        code.emit(&[0xb9]);
        code.imm(pc + 8);
    } else {
        plan.read(code, Cx, reg(rn));
    }
    let offset = w & 4095;
    let delta = if up { offset } else { offset.wrapping_neg() };
    if indexed {
        plan.read(code, Ax, reg(rm));
        code.emit(&[if up { 0x01 } else { 0x29 }, 0xc1]); // add/sub ecx,eax
    } else if pre && offset != 0 {
        code.emit(&[0x81, 0xc1]);
        code.imm(delta);
    }
    if byte {
        plan.byte_address(code, backend, store);
    } else {
        plan.address32(code, backend, store);
    }
    if store {
        plan.read(code, Ax, reg(rd));
    }
    if backend.is_shadow() {
        code.emit(&[0x67]);
    }
    match (store, byte) {
        (true, true) => code.emit(&[0x88, 0x01]),
        (false, true) => code.emit(&[0x0f, 0xb6, 0x01]),
        (true, false) => code.emit(&[0x89, 0x01]),
        (false, false) => code.emit(&[0x8b, 0x01]),
    }
    if !store {
        plan.write(code, reg(rd), Ax);
    }
    if writeback {
        plan.read(code, Ax, reg(rn));
        if let Ok(small) = i8::try_from(delta as i32) {
            code.emit(&[0x83, 0xc0, small as u8]);
        } else {
            code.emit(&[0x05]);
            code.imm(delta);
        }
        plan.write(code, reg(rn), Ax);
    }
    true
}

pub(super) fn block(
    words: &[u32],
    start: u32,
    plan: &Plan,
    backend: Backend,
    trace: bool,
) -> Result<(Code, usize), String> {
    debug_assert!(!words.is_empty() && words.len() <= BLOCK_WORDS);
    let mut code = Code::default();
    for (i, &word) in words.iter().enumerate() {
        let pc = start + 4 * i as u32;
        let next = pc + 4;
        let cond = word >> 28;
        let skip = predicate(&mut code, cond);
        let w = word & 0x0fff_ffff;
        let mut end = true;
        let supported = match w {
            _ if cond == 15 => false, // unconditional extension space
            _ if trace && word == STOP => {
                plan.key32(&mut code, pc);
                code.stop(BREAK);
                true
            }
            _ if w >> 25 == 5 => {
                if w & (1 << 24) != 0 {
                    code.emit(&[0xb8]);
                    code.imm(next);
                    plan.write(&mut code, reg(14), Ax);
                }
                let delta = ((word << 8) as i32) >> 6;
                plan.key32(&mut code, (pc + 8).wrapping_add_signed(delta));
                code.dispatch();
                true
            }
            _ if !trace && w & !15 == 0x012f_ff10 && w & 15 != 15 => {
                plan.key32(&mut code, pc);
                plan.read(&mut code, Ax, reg((w & 15) as usize));
                code.emit(&[0xa8, 3]); // only word-aligned ARM-state BX targets
                let valid = code.jcc(4);
                code.fault(Ax, TARGET_FAULT);
                code.stop(TRAP);
                code.patch(valid);
                code.key_from_ax();
                code.dispatch();
                true
            }
            _ if !trace && w >> 24 == 15 => {
                plan.key32(&mut code, pc);
                code.stop(RESULT); // host validates the immediate and r7 after sync
                true
            }
            _ if w >> 26 == 0 => {
                end = false;
                alu(&mut code, plan, w)
            }
            _ if w >> 26 == 1 => {
                end = false;
                transfer(&mut code, plan, backend, pc, w)
            }
            _ => false,
        };
        if !supported {
            if trace {
                return Err(format!("unsupported trace word {word:#010x} at {pc:#010x}"));
            }
            // Defer the exception until execution reaches the offending word.
            plan.key32(&mut code, pc);
            code.put32(offset_of!(Execution, fault_kind), INSTRUCTION_FAULT);
            code.stop(TRAP);
            end = true;
        }
        if let Some(at) = skip {
            code.patch(at);
        }
        if end || i + 1 == words.len() {
            if !end || skip.is_some() {
                plan.key32(&mut code, next);
                code.dispatch();
            }
            return Ok((code, i + 1));
        }
    }
    unreachable!()
}

pub(super) fn translate(
    words: &[u32],
    plan: &Plan,
    backend: Backend,
    limit: usize,
) -> Result<Vec<(u64, Code)>, String> {
    assert!((1..=BLOCK_WORDS).contains(&limit));
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let start = BASE + 4 * i as u32;
        let (code, count) = block(
            &words[i..words.len().min(i + limit)],
            start,
            plan,
            backend,
            true,
        )?;
        blocks.push((start.into(), code));
        i += count;
    }
    Ok(blocks)
}
