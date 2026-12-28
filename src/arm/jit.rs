//! ARM and Thumb translation. Faults leave the instruction's PC and mode
//! in the execution key. Only the trace harness treats BKPT as success.
use super::*;
mod dsp;
pub(super) mod thumb;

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
        operation(code, op, flags);
    }
    finish_alu(code, plan, op, rd, flags);
    true
}

// Both encodings use the ARM data-processing opcode here. Operands are
// in EAX and ECX. The result and x64 condition codes feed finish_alu.
fn operation(code: &mut Code, op: u32, flags: bool) {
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

fn finish_alu(code: &mut Code, plan: &Plan, op: u32, rd: usize, flags: bool) {
    if !matches!(op, 8 | 10) {
        plan.write(code, reg(rd), Ax);
    }
    if flags {
        set_flag(code, N, 8);
        set_flag(code, Z, 4);
        if matches!(op, 2 | 4 | 10) {
            set_flag(code, C, if op == 4 { 2 } else { 3 }); // no borrow on SUB
            set_flag(code, V, 0);
        }
    }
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
        code.imm(pc.wrapping_add(8));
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
    access(code, plan, backend, rd, store, byte);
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

// ECX holds the guest address. A load into PC leaves its value in EAX
// for target validation before the caller commits writeback.
fn access(code: &mut Code, plan: &Plan, backend: Backend, rd: usize, store: bool, byte: bool) {
    if byte {
        plan.byte_address(code, backend, store);
    } else {
        plan.address32(code, backend, store);
    }
    if store {
        plan.read(code, Ax, reg(rd));
    }
    // Supervisor shadow faults can replace the zero-extended guest
    // address in RCX with a checked high pointer for this access alone.
    if backend.is_shadow() && !plan.managed() {
        code.emit(&[0x67]);
    }
    match (store, byte) {
        (true, true) => code.emit(&[0x88, 0x01]),
        (false, true) => code.emit(&[0x0f, 0xb6, 0x01]),
        (true, false) => code.emit(&[0x89, 0x01]),
        (false, false) => code.emit(&[0x8b, 0x01]),
    }
    if !store && rd != 15 {
        plan.write(code, reg(rd), Ax);
    }
}

fn link(code: &mut Code, plan: &Plan, return_key: u32) {
    code.emit(&[0xb8]);
    code.imm(return_key);
    plan.write(code, reg(14), Ax);
}

// The code pointer in EAX is already a dispatch key. Only low bits 10
// would select ARM at a non-word-aligned address.
fn exchange(code: &mut Code, plan: &Plan) {
    code.emit(&[0xa8, 1]); // test al,1
    let thumb = code.jcc(5);
    code.emit(&[0xa8, 2]);
    let arm = code.jcc(4);
    code.fault(Ax, TARGET_FAULT);
    plan.exception(code);
    code.patch(thumb);
    code.patch(arm);
    code.key_from_ax();
}

fn branch_register(code: &mut Code, plan: &Plan, key: u32, rm: usize, call: bool) {
    plan.key32(code, key);
    plan.read(code, Ax, reg(rm));
    exchange(code, plan);
    if call {
        // BLX LR must branch to the old LR.
        link(
            code,
            plan,
            key.wrapping_add(if key & 1 == 0 { 4 } else { 2 }),
        );
    }
    code.dispatch();
}

struct Multiple {
    rn: usize,
    list: u32,
    load: bool,
    up: bool,
    before: bool,
    writeback: bool,
}

impl Multiple {
    fn stack(list: u32, pop: bool) -> Self {
        Self {
            rn: 13,
            list,
            load: pop,
            up: pop,
            before: !pop,
            writeback: true,
        }
    }
}

fn multiple(code: &mut Code, plan: &Plan, backend: Backend, key: u32, op: Multiple) -> bool {
    let Multiple {
        rn,
        list,
        load,
        up,
        before,
        writeback,
    } = op;
    let in_list = list & (1 << rn) != 0;
    if rn == 15
        || list == 0
        || (list & 0x8000 != 0 && (!load || list & 0x4000 != 0))
        || (writeback && in_list && (load || list.trailing_zeros() as usize != rn))
    {
        return false;
    }
    plan.key32(code, key);
    let size = 4 * list.count_ones() as i8;
    let mut offset = match (up, before) {
        (true, false) => 0,
        (true, true) => 4,
        (false, false) => 4 - size,
        (false, true) => -size,
    };
    // A load can replace Rn before the last word. Save the original outside
    // architectural state so it survives a refill, even with all pins in use.
    let mut base = reg(rn);
    let overlap = load && in_list && list >> (rn + 1) != 0;
    // Under the base-restored abort model delay the load into Rn until
    // all later words succeed. Freestanding guests keep partial loads.
    let delay = overlap && plan.managed();
    let temp = Field {
        offset: offset_of!(Context, scratch),
        width: Width::W32,
    };
    if overlap && !delay {
        plan.read(code, Ax, base);
        base = temp;
        plan.write(code, base, Ax);
    }
    for rd in 0..16 {
        if list & (1 << rd) == 0 {
            continue;
        }
        plan.read(code, Cx, base);
        if offset != 0 {
            code.emit(&[0x83, 0xc1, offset as u8]);
        }
        if delay && rd == rn {
            access(code, plan, backend, 15, false, false);
            plan.write(code, temp, Ax);
        } else {
            access(code, plan, backend, rd, !load, false);
        }
        if rd == 15 {
            exchange(code, plan);
        }
        offset += 4;
    }
    if delay {
        plan.read(code, Ax, temp);
        plan.write(code, reg(rn), Ax);
    }
    if writeback {
        plan.read(code, Ax, base);
        code.emit(&[0x83, 0xc0, (if up { size } else { -size }) as u8]);
        plan.write(code, reg(rn), Ax);
    }
    if list & 0x8000 != 0 {
        code.dispatch();
    }
    true
}

fn fault(code: &mut Code, plan: &Plan, key: u32, kind: u32) {
    plan.key32(code, key);
    code.put32(offset_of!(Execution, fault_kind), kind);
    plan.exception(code);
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
        let next = pc.wrapping_add(4);
        let cond = word >> 28;
        let skip = predicate(&mut code, cond);
        let w = word & 0x0fff_ffff;
        let mut end = true;
        let supported = match w {
            _ if !trace && cond == 15 && w >> 25 == 5 => {
                // BLX immediate uses bit 24 as target bit 1.
                let delta = ((word << 8) as i32) >> 6;
                let target = pc.wrapping_add(8).wrapping_add_signed(delta) | ((w >> 23) & 2) | 1;
                link(&mut code, plan, next);
                plan.key32(&mut code, target);
                code.dispatch();
                true
            }
            _ if cond == 15 => false,
            _ if plan.managed() && crate::arm_system::system_instruction(w) => {
                plan.key32(&mut code, pc);
                plan.instruction(&mut code, w);
                true
            }
            _ if trace && word == STOP => {
                plan.key32(&mut code, pc);
                code.stop(BREAK);
                true
            }
            _ if w >> 25 == 5 => {
                if w & (1 << 24) != 0 {
                    link(&mut code, plan, next);
                }
                let delta = ((word << 8) as i32) >> 6;
                plan.key32(&mut code, pc.wrapping_add(8).wrapping_add_signed(delta));
                code.dispatch();
                true
            }
            _ if !trace && w & !0x2f == 0x012f_ff10 && w & 15 != 15 => {
                branch_register(&mut code, plan, pc, (w & 15) as usize, w & 0x20 != 0);
                true
            }
            _ if !trace && w >> 25 == 4 && w & (1 << 22) == 0 => {
                end = w & 0x8000 != 0;
                let op = Multiple {
                    rn: (w >> 16 & 15) as usize,
                    list: w & 0xffff,
                    load: w & (1 << 20) != 0,
                    up: w & (1 << 23) != 0,
                    before: w & (1 << 24) != 0,
                    writeback: w & (1 << 21) != 0,
                };
                multiple(&mut code, plan, backend, pc, op)
            }
            0x049d_f004 if !trace => {
                multiple(&mut code, plan, backend, pc, Multiple::stack(1 << 15, true))
            }
            _ if !trace && w >> 24 == 15 => {
                plan.key32(&mut code, pc);
                code.stop(RESULT); // host validates the immediate and r7 after sync
                true
            }
            _ if !trace && w & 0x0f90_0000 == 0x0100_0000 => {
                end = false;
                dsp::emit(&mut code, plan, w)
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
            fault(&mut code, plan, pc, INSTRUCTION_FAULT);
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
