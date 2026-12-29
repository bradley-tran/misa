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

// EDX holds Rm, CL holds Rs[7:0]. x64 masks shift counts to five bits.
// Handle zero and large shifts before the native shift to retain ARM carry.
fn register_shift(code: &mut Code, plan: &Plan, w: u32, carry: bool) {
    let kind = (w >> 5 & 3) as usize;
    code.emit(&[0x89, 0xca]);
    plan.read(code, Cx, reg((w >> 8 & 15) as usize));
    code.emit(&[0x84, 0xc9]);
    let zero = code.jcc(4);
    if kind == 3 {
        code.emit(&[0xd3, 0xca, 0x0f, 0xba, 0xe2, 31]); // ror edx,cl; bt edx,31
    } else {
        code.emit(&[0x80, 0xf9, 32]);
        let small = code.jcc(2);
        if kind == 2 {
            code.emit(&[0xc1, 0xfa, 31, 0xd1, 0xfa]);
        } else {
            // At 32 only, carry is bit 0 (left) or bit 31 (right).
            code.emit(&[0x0f, 0x94, 0xc1]);
            if kind == 1 {
                code.emit(&[0xc1, 0xea, 31]);
            }
            code.emit(&[0x20, 0xca, 0xd1, 0xea, 0xba]);
            code.imm(0);
        }
        let done = code.jump();
        code.patch(small);
        code.emit(&[0xd3, [0xe2, 0xea, 0xfa][kind]]);
        code.patch(done);
    }
    if carry {
        set_flag(code, C, 2);
    }
    code.patch(zero);
    code.emit(&[0x89, 0xd1]);
}

fn operand(code: &mut Code, plan: &Plan, dst: Scratch, index: usize, pc: u32) {
    if index == 15 {
        code.emit(&[0xb8 + dst as u8]);
        code.imm(pc.wrapping_add(8));
    } else {
        plan.read(code, dst, reg(index));
    }
}

fn alu(code: &mut Code, plan: &Plan, pc: u32, w: u32) -> bool {
    let op = w >> 21 & 15;
    let rn = (w >> 16 & 15) as usize;
    let rd = (w >> 12 & 15) as usize;
    let rm = (w & 15) as usize;
    let flags = w & (1 << 20) != 0;
    let immediate = w & (1 << 25) != 0;
    let test = matches!(op, 8..=11);
    let variable = !immediate && w & 16 != 0;
    if (rd == 15 && flags)
        || (test && (!flags || rd != 0))
        || (matches!(op, 13 | 15) && rn != 0)
        || (variable && (w & 128 != 0 || w >> 8 & 15 == 15 || [rd, rn, rm].contains(&15)))
    {
        return false;
    }
    if !matches!(op, 13 | 15) {
        operand(code, plan, Ax, rn, pc);
    }
    let arithmetic = matches!(op, 2..=7 | 10 | 11);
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
            operand(code, plan, Cx, rm, pc);
            if variable {
                register_shift(code, plan, w, shifter_carry);
            } else {
                shift(code, w, shifter_carry);
            }
        }
        operation(code, op, flags);
    }
    finish_alu(code, plan, op, rd, flags);
    true
}

// Both encodings use the ARM data-processing opcode here. Operands are
// in EAX and ECX. The result and x64 condition codes feed finish_alu.
fn operation(code: &mut Code, op: u32, flags: bool) {
    if matches!(op, 3 | 7) {
        code.emit(&[0x91]);
    } // xchg eax,ecx
    if matches!(op, 5..=7) {
        code.emit(&[0x41, 0x80, 0x7f, C, 1]); // CF = !C
        if op == 5 {
            code.emit(&[0xf5]);
        }
    }
    match op {
        0 | 8 => code.emit(&[0x21, 0xc8]),      // AND, TST
        1 | 9 => code.emit(&[0x31, 0xc8]),      // EOR, TEQ
        2 | 3 | 10 => code.emit(&[0x29, 0xc8]), // SUB, RSB, CMP
        4 | 11 => code.emit(&[0x01, 0xc8]),     // ADD, CMN
        5 => code.emit(&[0x11, 0xc8]),          // ADC
        6 | 7 => code.emit(&[0x19, 0xc8]),      // SBC, RSC
        12 => code.emit(&[0x09, 0xc8]),         // ORR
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
    if rd == 15 {
        code.emit(&[0x83, 0xe0, 0xfc]); // data-processing writes stay in ARM
        code.key_from_ax();
        code.dispatch();
    } else if !matches!(op, 8..=11) {
        plan.write(code, reg(rd), Ax);
    }
    if flags {
        set_flag(code, N, 8);
        set_flag(code, Z, 4);
        if matches!(op, 2..=7 | 10 | 11) {
            set_flag(code, C, if matches!(op, 4 | 5 | 11) { 2 } else { 3 }); // no borrow on SUB
            set_flag(code, V, 0);
        }
    }
}

fn multiply(code: &mut Code, plan: &Plan, w: u32) -> bool {
    let hi = (w >> 16 & 15) as usize;
    let lo = (w >> 12 & 15) as usize;
    let rs = (w >> 8 & 15) as usize;
    let rm = (w & 15) as usize;
    let long = w & (1 << 23) != 0;
    let accumulate = w & (1 << 21) != 0;
    let flags = w & (1 << 20) != 0;
    if [hi, lo, rs, rm].contains(&15) || (long && lo == hi) || (!long && !accumulate && lo != 0) {
        return false;
    }
    plan.read(code, Ax, reg(rm));
    plan.read(code, Cx, reg(rs));
    if long {
        // EDX:EAX = EAX * ECX. MOVs used for register bindings preserve CF.
        code.emit(&[0xf7, if w & (1 << 22) != 0 { 0xe9 } else { 0xe1 }]);
        if accumulate {
            plan.read(code, Cx, reg(lo));
            code.emit(&[0x01, 0xc8]);
            plan.read(code, Cx, reg(hi));
            code.emit(&[0x11, 0xca]);
        }
        plan.write(code, reg(lo), Ax);
        code.emit(&[0x89, 0xd1]);
        plan.write(code, reg(hi), Cx);
        if flags {
            code.emit(&[0x85, 0xc9]);
            set_flag(code, N, 8);
            code.emit(&[0x09, 0xc8]);
            set_flag(code, Z, 4);
        }
    } else {
        code.emit(&[0x0f, 0xaf, 0xc1]);
        if accumulate {
            plan.read(code, Cx, reg(lo));
            code.emit(&[0x01, 0xc8]);
        }
        plan.write(code, reg(hi), Ax);
        if flags {
            code.emit(&[0x85, 0xc0]);
            set_flag(code, N, 8);
            set_flag(code, Z, 4);
        }
    }
    true
}

#[derive(Clone, Copy)]
enum Size {
    Word,
    Byte,
    Half,
    SignedByte,
    SignedHalf,
}

fn transfer(code: &mut Code, plan: &Plan, backend: Backend, pc: u32, w: u32) -> bool {
    let rn = (w >> 16 & 15) as usize;
    let rd = (w >> 12 & 15) as usize;
    let rm = (w & 15) as usize;
    let pre = w & (1 << 24) != 0;
    let up = w & (1 << 23) != 0;
    let update = w & (1 << 21) != 0;
    let load = w & (1 << 20) != 0;
    let writeback = !pre || update;
    let extra = w & (1 << 26) == 0;
    let bit22 = w & (1 << 22) != 0;
    let indexed = if extra { !bit22 } else { w & (1 << 25) != 0 };
    let pair = extra && !load && w & 64 != 0;
    let store = if pair { w & 32 != 0 } else { !load };
    let user = !pre && update;
    if (user && (!plan.managed() || extra || rd == 15))
        || (writeback && (rn == 15 || rd == rn || (pair && rd + 1 == rn)))
        || (rd == 15 && (extra || store || bit22))
        || (pair && (rd & 1 != 0 || rd >= 14))
        || (indexed
            && (rm == 15
                || (writeback && rm == rn)
                || if extra { w & 0xf00 != 0 } else { w & 16 != 0 }))
    {
        return false;
    }
    let size = if extra && !pair {
        match w >> 5 & 3 {
            1 => Size::Half,
            2 => Size::SignedByte,
            _ => Size::SignedHalf,
        }
    } else if !extra && bit22 {
        Size::Byte
    } else {
        Size::Word
    };
    plan.key32(code, pc);
    let offset = if extra {
        (w >> 4 & 240) | (w & 15)
    } else {
        w & 4095
    };
    let delta = if up { offset } else { offset.wrapping_neg() };
    if indexed {
        plan.read(code, Cx, reg(rm));
        if !extra {
            shift(code, w, false);
        }
        operand(code, plan, Ax, rn, pc);
        if up {
            code.emit(&[0x01, 0xc1]);
        } else {
            code.emit(&[0x29, 0xc8, 0x89, 0xc1]);
        }
    } else {
        operand(code, plan, Cx, rn, pc);
        if pre && offset != 0 {
            code.emit(&[0x81, 0xc1]);
            code.imm(delta);
        }
    }
    // Save the update separately: an overlapping load may replace Rm, and
    // a page fault must leave the original base in the register file.
    let adjusted = Field {
        offset: offset_of!(Context, adjusted),
        width: Width::W32,
    };
    if writeback && indexed {
        plan.write(code, adjusted, Cx);
        if !pre {
            plan.read(code, Cx, reg(rn));
        }
    }
    if pair {
        let address = Field {
            offset: offset_of!(Context, address),
            width: Width::W32,
        };
        plan.aligned(code, 7);
        plan.write(code, address, Cx);
        sized_access(code, plan, backend, rd, store, size);
        plan.read(code, Cx, address);
        code.emit(&[0x83, 0xc1, 4]);
        sized_access(code, plan, backend, rd + 1, store, size);
    } else if user {
        let width = if bit22 { 1 } else { 4 };
        if !bit22 {
            plan.aligned(code, 3);
        }
        // Never reuse a privileged shadow or software TLB entry.
        access_args(
            code,
            plan,
            Some(reg(rd)),
            store,
            width | crate::arm_system::USER_ACCESS,
        );
        plan.refill_address(code, store);
        memory_op(code, plan, Some(reg(rd)), store, size, false);
    } else {
        sized_access(code, plan, backend, rd, store, size);
    }
    if rd == 15 {
        exchange(code, plan);
    }
    if writeback {
        if indexed {
            plan.read(code, Ax, adjusted);
        } else {
            plan.read(code, Ax, reg(rn));
            if let Ok(small) = i8::try_from(delta as i32) {
                code.emit(&[0x83, 0xc0, small as u8]);
            } else {
                code.emit(&[0x05]);
                code.imm(delta);
            }
        }
        plan.write(code, reg(rn), Ax);
    }
    if rd == 15 {
        code.dispatch();
    }
    true
}

fn access(code: &mut Code, plan: &Plan, backend: Backend, rd: usize, store: bool, byte: bool) {
    sized_access(
        code,
        plan,
        backend,
        rd,
        store,
        if byte { Size::Byte } else { Size::Word },
    );
}

fn sized_access(
    code: &mut Code,
    plan: &Plan,
    backend: Backend,
    rd: usize,
    store: bool,
    size: Size,
) {
    field_access(
        code,
        plan,
        backend,
        (rd != 15).then(|| reg(rd)),
        store,
        size,
    );
}

// ECX holds the guest address. R8 carries width, access flags and store data.
fn access_args(code: &mut Code, plan: &Plan, field: Option<Field>, store: bool, flags: u32) {
    if store {
        plan.read(code, Ax, field.unwrap());
        code.emit(&[0x41, 0x89, 0xc0, 0x49, 0xc1, 0xe0, 32, 0x49, 0x81, 0xc8]);
    } else {
        code.emit(&[0x41, 0xb8]);
    }
    code.imm(flags);
}

fn field_access(
    code: &mut Code,
    plan: &Plan,
    backend: Backend,
    field: Option<Field>,
    store: bool,
    size: Size,
) {
    let width = match size {
        Size::Word => 4,
        Size::Half | Size::SignedHalf => 2,
        _ => 1,
    };
    if plan.managed() {
        access_args(code, plan, field, store, width);
    }
    if width == 4 {
        plan.address32(code, backend, store);
    } else {
        if width == 2 {
            plan.aligned(code, 1);
        }
        plan.byte_address(code, backend, store);
    }
    memory_op(
        code,
        plan,
        field,
        store,
        size,
        backend.is_shadow() && !plan.managed(),
    );
}

fn memory_op(
    code: &mut Code,
    plan: &Plan,
    field: Option<Field>,
    store: bool,
    size: Size,
    addr32: bool,
) {
    if store {
        plan.read(code, Ax, field.unwrap());
    }
    if addr32 {
        code.emit(&[0x67]);
    }
    match (store, size) {
        (true, Size::Byte) => code.emit(&[0x88, 0x01]),
        (true, Size::Half) => code.emit(&[0x66, 0x89, 0x01]),
        (true, Size::Word) => code.emit(&[0x89, 0x01]),
        (true, _) => unreachable!(),
        (false, Size::Byte) => code.emit(&[0x0f, 0xb6, 0x01]),
        (false, Size::SignedByte) => code.emit(&[0x0f, 0xbe, 0x01]),
        (false, Size::Half) => code.emit(&[0x0f, 0xb7, 0x01]),
        (false, Size::SignedHalf) => code.emit(&[0x0f, 0xbf, 0x01]),
        (false, Size::Word) => code.emit(&[0x8b, 0x01]),
    }
    if !store && let Some(dst) = field {
        plan.write(code, dst, Ax);
    }
}

fn swap(code: &mut Code, plan: &Plan, backend: Backend, pc: u32, w: u32) -> bool {
    let rn = (w >> 16 & 15) as usize;
    let rd = (w >> 12 & 15) as usize;
    let rm = (w & 15) as usize;
    if [rn, rd, rm].contains(&15) || rn == rm || rn == rd {
        return false;
    }
    let byte = w & (1 << 22) != 0;
    plan.key32(code, pc);
    plan.read(code, Cx, reg(rn));
    if !byte {
        plan.aligned(code, 3);
    }
    if plan.managed() {
        // Check write permission before changing either operand. Device
        // registers do not support the locked read-modify-write cycle.
        access_args(
            code,
            plan,
            None,
            false,
            crate::arm_system::SWAP_ACCESS | if byte { 1 } else { 4 },
        );
        plan.refill_address(code, true);
    } else {
        plan.byte_address(code, backend, true);
    }
    plan.read(code, Ax, reg(rm));
    if backend.is_shadow() && !plan.managed() {
        code.emit(&[0x67]);
    }
    if byte {
        code.emit(&[0x86, 0x01, 0x0f, 0xb6, 0xc0]); // xchg al,[rcx]; movzx eax,al
    } else {
        code.emit(&[0x87, 0x01]);
    }
    plan.write(code, reg(rd), Ax);
    true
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
    s_bit_word: Option<u32>, // LDM exception return or User-bank transfer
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
            s_bit_word: None,
        }
    }
}

fn compare_mode(code: &mut Code, plan: &Plan, mode: u32) {
    plan.read(
        code,
        Ax,
        Field {
            offset: offset_of!(Context, sys.control),
            width: Width::W32,
        },
    );
    code.emit(&[0x83, 0xe0, 31, 0x3c, mode as u8]);
}

fn multiple(code: &mut Code, plan: &Plan, backend: Backend, key: u32, op: Multiple) -> bool {
    let Multiple {
        rn,
        list,
        load,
        up,
        before,
        writeback,
        s_bit_word,
    } = op;
    let user_bank = s_bit_word.is_some() && list & 0x8000 == 0;
    let in_list = list & (1 << rn) != 0;
    if rn == 15
        || list == 0
        || (user_bank && writeback)
        || (list & 0x8000 != 0 && (!load || (list & 0x4000 != 0 && s_bit_word.is_none())))
        || (writeback && in_list && (load || list.trailing_zeros() as usize != rn))
    {
        return false;
    }
    plan.key32(code, key);
    if s_bit_word.is_some() {
        // User and System have no SPSR. Reject before touching any registers.
        compare_mode(code, plan, crate::arm_system::USR);
        let user = code.jcc(4);
        code.emit(&[0x3c, crate::arm_system::SYS as u8]);
        let valid = code.jcc(5);
        code.patch(user);
        fault(code, plan, key, INSTRUCTION_FAULT);
        code.patch(valid);
    }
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
    let delay = overlap && plan.managed() && !(user_bank && rn >= 13);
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
        // With S set and no PC, the transfer uses the User bank while
        // the address always comes from the active mode. Only FIQ banks r8-r12.
        let field = if delay && rd == rn {
            Some(temp)
        } else {
            (rd != 15).then(|| reg(rd))
        };
        if user_bank && rd >= 13 {
            let slot = Field {
                offset: offset_of!(Context, sys.sp_lr) + (rd - 13) * 4,
                width: Width::W32,
            };
            field_access(code, plan, backend, Some(slot), !load, Size::Word);
        } else if user_bank && rd >= 8 {
            compare_mode(code, plan, crate::arm_system::FIQ);
            let normal = code.jcc(5);
            let slot = Field {
                offset: offset_of!(Context, sys.high) + (rd - 8) * 4,
                width: Width::W32,
            };
            field_access(code, plan, backend, Some(slot), !load, Size::Word);
            let done = code.jump();
            code.patch(normal);
            field_access(code, plan, backend, field, !load, Size::Word);
            code.patch(done);
        } else {
            field_access(code, plan, backend, field, !load, Size::Word);
        }
        if rd == 15 {
            if s_bit_word.is_some() {
                plan.write(
                    code,
                    Field {
                        offset: offset_of!(Context, return_pc),
                        width: Width::W32,
                    },
                    Ax,
                );
            } else {
                exchange(code, plan);
            }
        }
        offset += 4;
    }
    if delay {
        let fiq = if user_bank && rn >= 8 {
            compare_mode(code, plan, crate::arm_system::FIQ);
            Some(code.jcc(4))
        } else {
            None
        };
        plan.read(code, Ax, temp);
        plan.write(code, reg(rn), Ax);
        if let Some(skip) = fiq {
            code.patch(skip);
        }
    }
    if writeback {
        plan.read(code, Ax, base);
        code.emit(&[0x83, 0xc0, (if up { size } else { -size }) as u8]);
        plan.write(code, reg(rn), Ax);
    }
    if let Some(word) = s_bit_word
        && !user_bank
    {
        // Only the status restore and bank switch require synchronization.
        plan.instruction(code, word);
    } else if list & 0x8000 != 0 {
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
            _ if cond == 15
                && w & 0x0d70_f000 == 0x0550_f000
                && (w & (1 << 25) == 0 || w & 16 == 0) =>
            {
                end = false;
                true // PLD is a non-faulting hint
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
            // Pretranslated benchmark traces have fixed control flow.
            _ if trace && w >> 26 <= 1 && (w >> 12 & 15 == 15 || w >> 16 & 15 == 15) => false,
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
            _ if !trace && w >> 25 == 4 && (w & (1 << 22) == 0 || plan.managed()) => {
                end = w & 0x8000 != 0;
                let op = Multiple {
                    rn: (w >> 16 & 15) as usize,
                    list: w & 0xffff,
                    load: w & (1 << 20) != 0,
                    up: w & (1 << 23) != 0,
                    before: w & (1 << 24) != 0,
                    writeback: w & (1 << 21) != 0,
                    s_bit_word: (w & (1 << 22) != 0).then_some(w),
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
            _ if w & 0x0fff_0ff0 == 0x016f_0f10 && w & 15 != 15 && w >> 12 & 15 != 15 => {
                end = false;
                plan.read(&mut code, Ax, reg((w & 15) as usize));
                code.emit(&[0x0f, 0xbd, 0xc0]); // bsr eax,eax
                let nonzero = code.jcc(5);
                code.emit(&[0xb8]);
                code.imm(63);
                code.patch(nonzero);
                code.emit(&[0x83, 0xf0, 31]);
                plan.write(&mut code, reg((w >> 12 & 15) as usize), Ax);
                true
            }
            _ if !trace && w & 0x0fb0_0ff0 == 0x0100_0090 => {
                end = false;
                swap(&mut code, plan, backend, pc, w)
            }
            _ if w & 0x0fc0_00f0 == 0x90 || w & 0x0f80_00f0 == 0x0080_0090 => {
                end = false;
                multiply(&mut code, plan, w)
            }
            _ if w & 0x0e00_0090 == 0x90 && w & 0x60 != 0 => {
                end = false;
                transfer(&mut code, plan, backend, pc, w)
            }
            _ if !trace && w & 0x0f90_0000 == 0x0100_0000 => {
                end = false;
                dsp::emit(&mut code, plan, w)
            }
            _ if w >> 26 == 0 => {
                end = w >> 12 & 15 == 15;
                alu(&mut code, plan, pc, w)
            }
            _ if w >> 26 == 1 => {
                end = w >> 12 & 15 == 15;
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
