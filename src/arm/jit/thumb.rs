//! Thumb encodings for the freestanding ARMv5TE runner.
use super::*;

enum Operand {
    Register(usize),
    Immediate(u32),
}

fn data(code: &mut Code, plan: &Plan, h: u32) -> bool {
    use Operand::*;
    let low = (h & 7) as usize;
    let src = (h >> 3 & 7) as usize;
    let dest = (h >> 8 & 7) as usize;
    // Map each form to the shared arithmetic emitter. MOVS register is
    // the zero-distance LSL encoding, which leaves carry unchanged.
    let (op, rd, rn, rhs, flags) = match h {
        0..=0x3f => (13, low, 0, Register(src), true),
        0x1800..=0x1fff => {
            let field = h >> 6 & 7;
            let rhs = if h & 0x400 != 0 {
                Immediate(field)
            } else {
                Register(field as usize)
            };
            (if h & 0x200 != 0 { 2 } else { 4 }, low, src, rhs, true)
        }
        0x2000..=0x3fff => {
            let op = [13, 10, 4, 2][(h >> 11 & 3) as usize];
            (op, dest, dest, Immediate(h & 255), true)
        }
        0x4280..=0x42bf => (10, low, low, Register(src), true),
        0x4400..=0x46ff if h & 0xc0 != 0 => {
            let rd = low | (h >> 4 & 8) as usize;
            let rm = (h >> 3 & 15) as usize;
            if rd == 15 || rm == 15 {
                return false;
            }
            let op = [4, 10, 13][(h >> 8 & 3) as usize];
            (op, rd, rd, Register(rm), op == 10)
        }
        0xa800..=0xafff => (4, dest, 13, Immediate((h & 255) * 4), false),
        0xb000..=0xb0ff => (
            if h & 128 == 0 { 4 } else { 2 },
            13,
            13,
            Immediate((h & 127) * 4),
            false,
        ),
        _ => return false,
    };
    if op != 13 {
        plan.read(code, Ax, reg(rn));
    }
    match rhs {
        Register(rm) => plan.read(code, Cx, reg(rm)),
        Immediate(n) => {
            code.emit(&[0xb9]);
            code.imm(n);
        }
    }
    operation(code, op, flags);
    finish_alu(code, plan, op, rd, flags);
    true
}

fn memory(code: &mut Code, plan: &Plan, backend: Backend, pc: u32, h: u32) {
    plan.key32(code, pc | 1);
    let rd = (h & 7) as usize;
    let rn = (h >> 3 & 7) as usize;
    let dest = (h >> 8 & 7) as usize;
    let store = h & 0x800 == 0;
    let (rd, store, byte, offset) = match h >> 12 {
        4 => {
            code.emit(&[0xb9]);
            code.imm((pc.wrapping_add(4) & !3).wrapping_add(4 * (h & 255)));
            (dest, false, false, 0)
        }
        5 => {
            plan.read(code, Cx, reg(rn));
            plan.read(code, Ax, reg((h >> 6 & 7) as usize));
            code.emit(&[0x01, 0xc1]);
            (rd, store, h & 0x400 != 0, 0)
        }
        6 | 7 => {
            plan.read(code, Cx, reg(rn));
            let byte = h & 0x1000 != 0;
            (rd, store, byte, (h >> 6 & 31) * if byte { 1 } else { 4 })
        }
        9 => {
            plan.read(code, Cx, reg(13));
            (dest, store, false, (h & 255) * 4)
        }
        _ => unreachable!(),
    };
    if offset != 0 {
        code.emit(&[0x81, 0xc1]);
        code.imm(offset);
    }
    access(code, plan, backend, rd, store, byte);
}

// A call consumes two halfwords but always terminates the block. 'n'
// excludes the optional lookahead halfword, which is only a legal suffix.
// Return the number of halfwords needed, including an inaccessible suffix.
// This keeps any block with a deferred fetch fault out of L2.
pub(in crate::arm) fn block(
    halves: &[[u8; 2]],
    n: usize,
    suffix_fsr: u32,
    start: u32,
    plan: &Plan,
    backend: Backend,
) -> (Code, usize) {
    let mut code = Code::default();
    for (i, &bytes) in halves[..n].iter().enumerate() {
        let pc = start + 2 * i as u32;
        let key = pc | 1;
        let h = u32::from(u16::from_le_bytes(bytes));
        let supported = match h {
            0x4700..=0x47ff if h & 7 == 0 && h & 0x78 != 0x78 => {
                branch_register(&mut code, plan, key, (h >> 3 & 15) as usize, h & 128 != 0);
                return (code, i + 1);
            }
            0x4800..=0x7fff | 0x9000..=0x9fff if h & 0xf200 != 0x5200 => {
                memory(&mut code, plan, backend, pc, h);
                true
            }
            0xb400..=0xb5ff | 0xbc00..=0xbdff => {
                let pop = h & 0x800 != 0;
                let mut list = h & 255;
                if h & 256 != 0 {
                    list |= 1 << if pop { 15 } else { 14 };
                }
                let ok = multiple(&mut code, plan, backend, key, Multiple::stack(list, pop));
                if ok && list & 0x8000 != 0 {
                    return (code, i + 1);
                }
                ok
            }
            0xc000..=0xcfff => {
                let rn = (h >> 8 & 7) as usize;
                let list = h & 255;
                let load = h & 0x800 != 0;
                let op = Multiple {
                    rn,
                    list,
                    load,
                    up: true,
                    before: false,
                    writeback: !load || list & (1 << rn) == 0,
                    s_bit_word: None,
                };
                multiple(&mut code, plan, backend, key, op)
            }
            0xd000..=0xddff | 0xe000..=0xe7ff => {
                let skip = if h < 0xe000 {
                    predicate(&mut code, h >> 8 & 15)
                } else {
                    None
                };
                let delta = if skip.is_some() {
                    (h as i8 as i32) * 2
                } else {
                    ((h << 21) as i32) >> 20
                };
                plan.key32(&mut code, pc.wrapping_add(4).wrapping_add_signed(delta) | 1);
                code.dispatch();
                if let Some(at) = skip {
                    code.patch(at);
                    plan.key32(&mut code, key.wrapping_add(2));
                    code.dispatch();
                }
                return (code, i + 1);
            }
            0xdf00..=0xdfff => {
                plan.key32(&mut code, key);
                if plan.managed() {
                    plan.instruction(&mut code, h);
                } else {
                    code.stop(RESULT);
                }
                return (code, i + 1);
            }
            0xf000..=0xf7ff => {
                let Some(&bytes) = halves.get(i + 1) else {
                    if plan.managed() {
                        code.put32(offset_of!(Context, sys.cp.ifsr), suffix_fsr);
                        code.put32(offset_of!(Execution, fault_va), pc.wrapping_add(2));
                    }
                    fault(&mut code, plan, key, FETCH_FAULT);
                    return (code, i + 2);
                };
                let tail = u32::from(u16::from_le_bytes(bytes));
                let high = ((h << 21) as i32) >> 9;
                let addr = pc
                    .wrapping_add(4)
                    .wrapping_add_signed(high + ((tail & 0x7ff) << 1) as i32);
                let target = match tail {
                    0xf800..=0xffff => addr | 1,
                    0xe800..=0xefff if tail & 1 == 0 => addr & !3,
                    _ => {
                        fault(&mut code, plan, key, INSTRUCTION_FAULT);
                        return (code, i + 2);
                    }
                };
                link(&mut code, plan, key.wrapping_add(4));
                plan.key32(&mut code, target);
                code.dispatch();
                return (code, i + 2);
            }
            _ => data(&mut code, plan, h),
        };
        if !supported {
            fault(&mut code, plan, key, INSTRUCTION_FAULT);
            return (code, i + 1);
        }
    }
    plan.key32(&mut code, start.wrapping_add(2 * n as u32) | 1);
    code.dispatch();
    (code, n)
}
