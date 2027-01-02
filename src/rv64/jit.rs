//! RV64GC to x64. RAX and RCX hold operands, RDX and R8 are scratch.
//! A faulting operation publishes its exact PC before any memory access.
use super::*;
use crate::execution::{
    Code, Field, Plan,
    Scratch::{Ax, Cx},
    Width,
};
use std::mem::offset_of;
use sv39::Context;

fn field(offset: usize) -> Field {
    Field {
        offset,
        width: Width::W64,
    }
}

fn x(index: u32) -> Field {
    field(offset_of!(Context, x) + index as usize * 8)
}

struct Block<'a> {
    code: Code,
    plan: &'a Plan,
    backend: Backend,
    pc: u64,
    rvc: bool,
    bare: Option<sv39::Config>,
    sbi: bool,
}

pub(super) fn block(
    mut bytes: &[u8],
    pc: u64,
    rvc: bool,
    sys: &sv39::System,
    limit: usize,
    plan: &Plan,
    backend: Backend,
) -> (Code, usize) {
    let available = bytes.len();
    let mut incomplete = false;
    let mut b = Block {
        code: Code::default(),
        plan,
        backend,
        pc,
        rvc,
        bare: (sys.satp == 0).then_some(sys.config),
        sbi: sys.config.sbi != 0,
    };
    for _ in 0..limit {
        let Some((half, rest)) = bytes.split_first_chunk::<2>() else {
            break;
        };
        let (raw, word, len) = if rvc && half[0] & 3 != 3 {
            let h = u16::from_le_bytes(*half);
            bytes = rest;
            (u32::from(h), compressed::expand(h), 2)
        } else {
            // Dispatch to the split instruction before walking the next page.
            let Some((full, rest)) = bytes.split_first_chunk::<4>() else {
                // The prefix affected block length. A patch to make it a
                // compressed instruction would change the next dispatch.
                incomplete = true;
                break;
            };
            let word = u32::from_le_bytes(*full);
            bytes = rest;
            (word, Some(word), 4)
        };
        let next = b.pc.wrapping_add(len);
        match word.and_then(|w| b.instruction(w, raw, next)) {
            Some(true) => return (b.code, available - bytes.len()),
            Some(false) => b.pc = next,
            None => {
                b.trap(2, u64::from(raw));
                return (b.code, available - bytes.len());
            }
        }
    }
    b.key(b.pc);
    b.code.dispatch();
    (
        b.code,
        if incomplete {
            0
        } else {
            available - bytes.len()
        },
    )
}

impl Block<'_> {
    fn constant(&mut self, value: u64) {
        self.code.emit(&[0x48, 0xb8]); // movabs rax, value
        self.code.emit(&value.to_le_bytes());
    }

    fn key(&mut self, pc: u64) {
        self.constant(pc);
        self.code.key_from_ax();
    }

    fn write(&mut self, rd: u32) {
        if rd != 0 {
            self.plan.write(&mut self.code, x(rd), Ax);
        }
    }

    fn trap(&mut self, cause: u32, value: u64) {
        self.key(self.pc);
        self.constant(value);
        self.plan
            .write(&mut self.code, field(offset_of!(Context, fault_value)), Ax);
        self.code.put32(offset_of!(Execution, fault_kind), cause);
        self.plan.exception(&mut self.code);
    }

    // A failed check leaves the original VA in RCX, even if the low bits
    // would otherwise hit a valid cached mapping.
    fn check(&mut self, cc: u8, cause: u32) {
        let ok = self.code.jcc(cc);
        self.plan
            .write(&mut self.code, field(offset_of!(Context, fault_value)), Cx);
        self.code.put32(offset_of!(Execution, fault_kind), cause);
        self.plan.exception(&mut self.code);
        self.code.patch(ok);
    }

    // Check FS on every execution, before even calculating a faulting VA.
    // Keep the original halfword for a disabled compressed FP transfer.
    fn fp_enabled(&mut self, raw: u32) {
        if self.plan.managed() {
            self.code.emit(&[0x41, 0xf7, 0x87]); // test dword [r15+status],FS
            self.code.imm(offset_of!(Context, sys.sstatus) as u32);
            self.code.imm(sv39::FS as u32);
            let enabled = self.code.jcc(5);
            self.trap(2, raw.into());
            self.code.patch(enabled);
        }
    }

    fn address(&mut self, rs1: u32, offset: i32) {
        self.key(self.pc);
        self.plan.read(&mut self.code, Cx, x(rs1));
        if offset != 0 {
            self.code.emit(&[0x48, 0x81, 0xc1]); // add rcx, sign-extended imm32
            self.code.imm(offset as u32);
        }
    }

    fn memory(&mut self, store: bool, f: u32, reg: u32, fp: bool, next: u64) {
        let width = 1 << (f & 3);
        if width > 1 {
            self.code.emit(&[0xf6, 0xc1, width - 1]); // test cl, mask
            self.check(4, if store { 6 } else { 4 });
        }
        // satp writes invalidate dispatch. Check the full VA before either
        // backend uses a truncated index, even on a warm hit.
        if self.sbi {
            let len = if fp {
                0
            } else {
                next.wrapping_sub(self.pc) as u8
            };
            self.code.put32(
                offset_of!(Context, transfer),
                u32::from_le_bytes([reg as u8, f as u8, len, u8::from(store)]),
            );
        }
        if let Some(config) = self.bare {
            if self.sbi {
                // All board addresses fit in 32 bits. Reject high aliases
                // before lookup and let the refill distinguish RAM from I/O.
                self.code.emit(&[0x89, 0xc8, 0x48, 0x39, 0xc1]); // mov eax,ecx; cmp rcx,rax
                self.check(4, if store { 7 } else { 5 });
            } else {
                self.code.emit(&[0x48, 0x81, 0xf9]); // cmp rcx,bytes
                self.code.imm(config.bytes);
                self.check(2, if store { 7 } else { 5 });
            }
        } else {
            self.code.emit(&[
                0x48, 0x89, 0xc8, 0x48, 0xc1, 0xe0, 25, 0x48, 0xc1, 0xf8, 25, 0x48, 0x39, 0xc8,
            ]);
            self.check(4, if store { 15 } else { 13 });
        }
        if self.backend.is_shadow() {
            // shl rcx,25; shr rcx,25; bts rcx,39 (PML4[1])
            self.code.emit(&[
                0x48, 0xc1, 0xe1, 25, 0x48, 0xc1, 0xe9, 25, 0x48, 0x0f, 0xba, 0xe9, 39,
            ]);
        } else {
            // mov rdx,rcx; shl rdx,25; shr rdx,37 (27-bit VPN)
            self.code
                .emit(&[0x48, 0x89, 0xca, 0x48, 0xc1, 0xe2, 25, 0x48, 0xc1, 0xea, 37]);
            self.plan.tlb_address(&mut self.code, self.backend, store);
        }
        let slot = if fp {
            field(offset_of!(Context, f) + reg as usize * 8)
        } else {
            x(reg)
        };
        if store {
            // A refill clobbers volatile registers. Read the source last.
            self.plan.read(&mut self.code, Ax, slot);
            self.code.emit(match f {
                0 => &[0x88, 0x01],
                1 => &[0x66, 0x89, 0x01],
                2 => &[0x89, 0x01],
                3 => &[0x48, 0x89, 0x01],
                _ => unreachable!(),
            });
            self.code.put32(offset_of!(Context, reservation), 0);
        } else {
            self.code.emit(match f {
                0 => &[0x48, 0x0f, 0xbe, 0x01],
                1 => &[0x48, 0x0f, 0xbf, 0x01],
                // FLW: mov eax,[rcx] / not eax / not rax. The 32-bit NOT
                // clears the high half, the 64-bit NOT fills it with ones.
                2 if fp => &[0x8b, 0x01, 0xf7, 0xd0, 0x48, 0xf7, 0xd0],
                2 => &[0x48, 0x63, 0x01],
                3 => &[0x48, 0x8b, 0x01],
                4 => &[0x0f, 0xb6, 0x01],
                5 => &[0x0f, 0xb7, 0x01],
                6 => &[0x8b, 0x01],
                _ => unreachable!(),
            });
            if fp || reg != 0 {
                self.plan.write(&mut self.code, slot, Ax);
            }
            if fp && self.plan.managed() {
                self.code.emit(&[0x41, 0x81, 0x8f]); // or dword [r15+status],FS
                self.code.imm(offset_of!(Context, sys.sstatus) as u32);
                self.code.imm(sv39::FS as u32);
            }
        }
    }

    fn link(&mut self, rd: u32, next: u64) {
        if rd != 0 {
            self.constant(next);
            self.write(rd);
        }
    }

    fn jump(&mut self, target: u64, rd: u32, next: u64) {
        if !self.rvc && target & 3 != 0 {
            self.trap(0, target);
        } else {
            self.link(rd, next);
            self.key(target);
            self.code.dispatch();
        }
    }

    // Some(true) ends the block. None emits an illegal-instruction trap
    // after any preceding instructions have executed.
    fn instruction(&mut self, word: u32, raw: u32, next: u64) -> Option<bool> {
        let op = word & 127;
        let f = word >> 12 & 7;
        let rd = word >> 7 & 31;
        let rs1 = word >> 15 & 31;
        let rs2 = word >> 20 & 31;
        let i = (word as i32) >> 20;
        let s = (i & !31) | rd as i32;
        match op {
            0x37 | 0x17 => {
                let upper = (word & !4095) as i32 as u64;
                self.constant(if op == 0x17 {
                    self.pc.wrapping_add(upper)
                } else {
                    upper
                });
                self.write(rd);
            }
            0x6f => {
                let delta =
                    (i & !0xfffff) | (word as i32 & 0xff000) | ((i & 1) << 11) | (i & 0x7fe);
                self.jump(self.pc.wrapping_add_signed(delta.into()), rd, next);
                return Some(true);
            }
            0x67 if f == 0 => {
                self.address(rs1, i);
                self.code.emit(&[0x48, 0x83, 0xe1, 0xfe]); // clear bit 0
                if !self.rvc {
                    self.code.emit(&[0xf6, 0xc1, 2]); // test bit 1
                    self.check(4, 0);
                }
                self.link(rd, next);
                self.code.emit(&[0x48, 0x89, 0xc8]); // mov rax,rcx
                self.code.key_from_ax();
                self.code.dispatch();
                return Some(true);
            }
            0x63 => {
                let cc = match f {
                    0 => 4,
                    1 => 5,
                    4 => 12,
                    5 => 13,
                    6 => 2,
                    7 => 3,
                    _ => return None,
                };
                let delta = (s & !0x801) | ((s & 1) << 11);
                self.plan.read(&mut self.code, Ax, x(rs1));
                self.plan.read(&mut self.code, Cx, x(rs2));
                self.code.emit(&[0x48, 0x39, 0xc8]);
                let taken = self.code.jcc(cc);
                self.key(next);
                self.code.dispatch();
                self.code.patch(taken);
                self.jump(self.pc.wrapping_add_signed(delta.into()), 0, next);
                return Some(true);
            }
            0x03 | 0x07 if (op == 3 && f <= 6) || matches!(f, 2 | 3) => {
                if op == 7 {
                    self.fp_enabled(raw);
                }
                self.address(rs1, i);
                self.memory(false, f, rd, op == 7, next);
            }
            0x23 | 0x27 if (op == 0x23 && f <= 3) || matches!(f, 2 | 3) => {
                if op == 0x27 {
                    self.fp_enabled(raw);
                }
                self.address(rs1, s);
                self.memory(true, f, rs2, op == 0x27, next);
            }
            0x13 | 0x33 | 0x1b | 0x3b => {
                let narrow = op & 8 != 0;
                let immediate = op & 32 == 0;
                let high = word >> 25;
                self.plan.read(&mut self.code, Ax, x(rs1));
                if immediate {
                    self.code.emit(&[0x48, 0xc7, 0xc1]); // mov rcx,sign-extended imm32
                    self.code.imm(i as u32);
                } else {
                    self.plan.read(&mut self.code, Cx, x(rs2));
                }
                if !immediate && high == 1 {
                    self.multiply_divide(f, narrow)?;
                } else {
                    self.alu(f, high, narrow, immediate)?;
                }
                if narrow {
                    self.code.emit(&[0x48, 0x98]); // cdqe, including unsigned W operations
                }
                self.write(rd);
            }
            0x0f if f == 0 => {} // one hart and ordinary RAM
            _ if op == 0x2f || (op == 0x0f && f == 1) => {
                self.key(self.pc);
                self.plan.instruction_at(
                    &mut self.code,
                    word,
                    crate::whp::vectors().rv64_instruction,
                    TRAP,
                );
                return Some(true);
            }
            0x73 if word == 0x0010_0073 => {
                self.trap(3, self.pc);
                return Some(true);
            }
            0x73 if self.plan.managed() && (f == 0 || !(1..=3).contains(&(word >> 20))) => {
                self.key(self.pc);
                self.plan.instruction(&mut self.code, word);
                return Some(true);
            }
            0x73 if word == 0x73 => {
                self.key(self.pc);
                self.code.stop(RESULT);
                return Some(true);
            }
            0x43 | 0x47 | 0x4b | 0x4f | 0x53 | 0x73 => {
                self.key(self.pc);
                self.plan.inline_instruction(
                    &mut self.code,
                    word,
                    crate::whp::vectors().rv64_instruction,
                    TRAP,
                );
            }
            _ => return None,
        }
        Some(false)
    }

    fn alu(&mut self, f: u32, high: u32, narrow: bool, immediate: bool) -> Option<()> {
        let high = if immediate && !matches!(f, 1 | 5) {
            0
        } else if immediate && !narrow {
            high & !1 // shamt[5]
        } else {
            high
        };
        // Validate before emitting any REX prefix for an illegal encoding.
        let bytes: &[u8] = match (f, high) {
            (0, 0) => &[0x01, 0xc8],
            (0, 32) if !immediate => &[0x29, 0xc8],
            (1, 0) => &[0xd3, 0xe0],
            (5, 0) => &[0xd3, 0xe8],
            (5, 32) => &[0xd3, 0xf8],
            (2, 0) if !narrow => &[0x39, 0xc8, 0x0f, 0x9c, 0xc0, 0x0f, 0xb6, 0xc0],
            (3, 0) if !narrow => &[0x39, 0xc8, 0x0f, 0x92, 0xc0, 0x0f, 0xb6, 0xc0],
            (4, 0) if !narrow => &[0x31, 0xc8],
            (6, 0) if !narrow => &[0x09, 0xc8],
            (7, 0) if !narrow => &[0x21, 0xc8],
            _ => return None,
        };
        self.sized(narrow, bytes);
        Some(())
    }

    fn sized(&mut self, narrow: bool, bytes: &[u8]) {
        if !narrow {
            self.code.emit(&[0x48]);
        }
        self.code.emit(bytes);
    }

    fn multiply_divide(&mut self, f: u32, narrow: bool) -> Option<()> {
        match f {
            0 => self.sized(narrow, &[0x0f, 0xaf, 0xc1]),
            1 if !narrow => self.code.emit(&[0x48, 0xf7, 0xe9, 0x48, 0x89, 0xd0]),
            2 if !narrow => {
                // MULHSU: correct the unsigned high half by subtracting
                // the multiplier when the multiplicand was negative.
                self.code.emit(&[
                    0x49, 0x89, 0xc0, 0x49, 0xc1, 0xf8, 63, 0x49, 0x21, 0xc8, 0x48, 0xf7, 0xe1,
                    0x4c, 0x29, 0xc2, 0x48, 0x89, 0xd0,
                ]);
            }
            3 if !narrow => self.code.emit(&[0x48, 0xf7, 0xe1, 0x48, 0x89, 0xd0]),
            4..=7 => self.divide(f, narrow),
            _ => return None,
        }
        Some(())
    }

    fn divide(&mut self, f: u32, narrow: bool) {
        // Divisor zero gives (-1, dividend). Handle signed -1 with NEG
        // so MIN / -1 cannot raise an x64 divide exception.
        self.sized(narrow, &[0x85, 0xc9]);
        let nonzero = self.code.jcc(5);
        self.code
            .emit(&[0x48, 0x89, 0xc2, 0x48, 0xc7, 0xc0, 255, 255, 255, 255]);
        let done = self.code.jump();
        self.code.patch(nonzero);
        if f & 1 == 0 {
            self.sized(narrow, &[0x83, 0xf9, 0xff]);
            let normal = self.code.jcc(5);
            self.sized(narrow, &[0xf7, 0xd8]);
            self.code.emit(&[0x31, 0xd2]);
            let skip = self.code.jump();
            self.code.patch(normal);
            self.sized(narrow, &[0x99]); // cdq / cqo
            self.sized(narrow, &[0xf7, 0xf9]);
            self.code.patch(skip);
        } else {
            self.code.emit(&[0x31, 0xd2]);
            self.sized(narrow, &[0xf7, 0xf1]);
        }
        self.code.patch(done);
        if f & 2 != 0 {
            self.code.emit(&[0x48, 0x89, 0xd0]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_ends_with_the_last_decoded_instruction() {
        let plan = Plan::new(false, &[]);
        let bytes = |half: &[u16]| {
            block(
                object::pod::bytes_of_slice(half),
                0x1002,
                true,
                &sv39::System::fixed(),
                BLOCK_WORDS,
                &plan,
                Backend::Shadow,
            )
            .1
        };
        // C.NOP, ADDI and a terminating jump, followed by unrelated code.
        assert_eq!(bytes(&[1, 0x13, 0, 0x6f, 0, 1]), 10);
        assert_eq!(bytes(&[1, 0, 1]), 4); // illegal compressed instruction
        assert_eq!(bytes(&[1, 0xffff, 0xffff, 1]), 6);
        assert_eq!(bytes(&[1, 1, 0x13]), 0); // incomplete prefix affects the block
        assert_eq!(bytes(&[1; BLOCK_WORDS + 1]), BLOCK_WORDS * 2);
    }
}
