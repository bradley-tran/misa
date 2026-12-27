//! A small RV32-to-x64 basic block translator. R15 points to Cpu and
//! R14 holds the runtime dispatcher and R13 the trap entry. RBX points
//! to the software TLB. R12 holds the Win64 software refill or shadow clear.
//! RSI holds the runtime helper for supervisor and atomic instructions.
//! Guest registers live in Cpu between instructions, including on faults.
use crate::abi::*;
use std::mem::offset_of;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Profile {
    Builtin,
    Elf,
    Supervisor,
    Linux,
}

#[derive(Debug, PartialEq)]
enum Alu {
    Add,
    Sub,
    Sll,
    Slt,
    Sltu,
    Xor,
    Srl,
    Sra,
    Or,
    And,
    MulDiv(u8),
}

#[derive(Debug, PartialEq)]
enum Instruction {
    Lui(u32),
    Auipc(u32),
    Arithmetic(Alu, Option<u32>),
    Load {
        offset: i32,
        width: u8,
        signed: bool,
    },
    Store {
        offset: i32,
        width: u8,
    },
    Branch {
        cc: u8,
        delta: i32,
    },
    Jal(i32),
    Jalr(i32),
    Fence,
    Ecall,
    Break,
    ReadCsr(usize),
    SfenceAll,
    Runtime,
}

fn decode(word: u32) -> Option<Instruction> {
    use Alu::*;
    use Instruction::*;
    let i = (word as i32) >> 20;
    let s = (i & !31) | ((word >> 7) & 31) as i32;
    let b = (s & !0x801) | ((s & 1) << 11);
    let high = word >> 25;
    Some(match (word & 0x7f, (word >> 12) & 7) {
        (0x37, _) => Lui(word & !0xfff),
        (0x17, _) => Auipc(word & !0xfff),
        (0x6f, _) => Jal((i & !0xfffff) | (word as i32 & 0xff000) | ((i & 1) << 11) | (i & 0x7fe)),
        (0x67, 0) => Jalr(i),
        (0x33, f) if high == 1 => Arithmetic(MulDiv(f as u8), None),
        (opcode @ (0x13 | 0x33), f) => {
            let immediate = opcode == 0x13;
            let op = match f {
                0 if !immediate && high == 32 => Sub,
                5 if high == 32 => Sra,
                _ if high != 0 && (!immediate || f == 1 || f == 5) => return None,
                0 => Add,
                1 => Sll,
                2 => Slt,
                3 => Sltu,
                4 => Xor,
                5 => Srl,
                6 => Or,
                7 => And,
                _ => unreachable!(),
            };
            Arithmetic(op, immediate.then_some(i as u32))
        }
        (0x03, f @ (0..=2 | 4 | 5)) => Load {
            offset: i,
            width: 1 << (f & 3),
            signed: f < 4,
        },
        (0x23, f @ 0..=2) => Store {
            offset: s,
            width: 1 << f,
        },
        (0x63, f) => Branch {
            // x64 condition codes E, NE, L, GE, B, AE.
            cc: match f {
                0 => 4,
                1 => 5,
                4 => 12,
                5 => 13,
                6 => 2,
                7 => 3,
                _ => return None,
            },
            delta: b,
        },
        (0x0f, 0) => Fence,
        _ if word == 0x0000_0073 => Ecall,
        _ if word == 0x0010_0073 => Break,
        _ if word == 0x1200_0073 => SfenceAll,
        (0x73, 2) if word >> 15 & 31 == 0 => ReadCsr(match word >> 20 {
            0x141 => offset_of!(Cpu, sepc),
            0x142 => offset_of!(Cpu, scause),
            0x143 => offset_of!(Cpu, stval),
            _ => return None,
        }),
        _ => return None,
    })
}

#[derive(Default)]
struct Block {
    bytes: Vec<u8>,
    misses: Vec<(usize, usize, bool)>,
    words: usize,
}

impl Block {
    fn emit(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    fn imm(&mut self, value: u32) {
        self.emit(&value.to_le_bytes());
    }

    fn put(&mut self, field: usize, value: u32) {
        self.emit(&[0x41, 0xc7, 0x87]); // mov dword ptr [r15+field], value
        self.imm(field as u32);
        self.imm(value);
    }

    fn store_rd(&mut self, rd: u8) {
        if rd != 0 {
            self.emit(&[0x41, 0x89, 0x47, rd * 4]); // mov [r15+4*rd], eax
        }
    }

    fn arithmetic(&mut self, op: Alu, rs1: u8, rs2: u8, immediate: Option<u32>) {
        use Alu::*;
        self.emit(&[0x41, 0x8b, 0x47, rs1 * 4]); // mov eax,[rs1]
        if let Some(value) = immediate {
            self.emit(&[0xb9]); // mov ecx,imm32
            self.imm(value);
        } else {
            self.emit(&[0x41, 0x8b, 0x4f, rs2 * 4]); // mov ecx,[rs2]
        }
        // Shifts by CL use only the low five bits for a 32-bit operand.
        self.emit(match op {
            Add => &[0x01, 0xc8],
            Sub => &[0x29, 0xc8],
            Sll => &[0xd3, 0xe0],
            Srl => &[0xd3, 0xe8],
            Sra => &[0xd3, 0xf8],
            Xor => &[0x31, 0xc8],
            Or => &[0x09, 0xc8],
            And => &[0x21, 0xc8],
            MulDiv(0) => &[0x0f, 0xaf, 0xc1],       // imul eax,ecx
            MulDiv(1) => &[0xf7, 0xe9, 0x89, 0xd0], // imul ecx; mov eax,edx
            // MULHSU: EAX is signed, writing ECX zero-extended the multiplier.
            MulDiv(2) => &[
                0x48, 0x63, 0xc0, 0x48, 0x0f, 0xaf, 0xc1, 0x48, 0xc1, 0xe8, 32,
            ],
            MulDiv(3) => &[0xf7, 0xe1, 0x89, 0xd0], // mul ecx; mov eax,edx
            MulDiv(f) => return self.divide(f),
            // cmp eax,ecx; setl / setb al; movzx eax,al
            Slt => &[0x39, 0xc8, 0x0f, 0x9c, 0xc0, 0x0f, 0xb6, 0xc0],
            Sltu => &[0x39, 0xc8, 0x0f, 0x92, 0xc0, 0x0f, 0xb6, 0xc0],
        });
    }

    fn divide(&mut self, f: u8) {
        // For zero divisors synthesize quotient = -1 and remainder = dividend.
        self.emit(&[0x85, 0xc9, 0x75, 9, 0x89, 0xc2, 0xb8]);
        self.imm(u32::MAX);
        self.emit(&[0xeb, 0]);
        let skip = self.bytes.len() - 1;
        if f & 1 == 0 {
            // Widen both operands so INT_MIN / -1 cannot raise x64 #DE.
            // movsxd rax,eax; movsxd rcx,ecx; cqo; idiv rcx
            self.emit(&[
                0x48, 0x63, 0xc0, 0x48, 0x63, 0xc9, 0x48, 0x99, 0x48, 0xf7, 0xf9,
            ]);
        } else {
            self.emit(&[0x31, 0xd2, 0xf7, 0xf1]); // xor edx,edx; div ecx
        }
        self.bytes[skip] = (self.bytes.len() - skip - 1) as u8;
        if f & 2 != 0 {
            self.emit(&[0x89, 0xd0]); // rem[u]: mov eax,edx
        }
    }

    fn trap(&mut self, pc: u32, cause: u32, value: u32) {
        self.put(PC, pc);
        self.put(offset_of!(Cpu, stval), value);
        self.put(offset_of!(Cpu, scause), cause);
        self.emit(&[0x41, 0xff, 0xe5]); // jmp r13
    }

    fn address(&mut self, rs1: u8, displacement: i32) {
        self.emit(&[0x41, 0x8b, 0x4f, rs1 * 4]); // mov ecx, [r15+4*rs1]
        if displacement != 0 {
            self.emit(&[0x81, 0xc1]); // add ecx, imm32 (RV32 wrapping)
            self.imm(displacement as u32);
        }
    }

    // ECX holds the effective address. Cpu.pc must identify the faulting
    // instruction before this check, including for a misaligned jump.
    fn check_alignment(&mut self, width: u8, cause: u32) {
        if width == 1 {
            return;
        }
        self.emit(&[0xf6, 0xc1, width - 1, 0x74, 0]); // test cl,mask; jz aligned
        let skip = self.bytes.len() - 1;
        self.emit(&[0x41, 0x89, 0x8f]);
        self.imm(offset_of!(Cpu, stval) as u32);
        self.put(offset_of!(Cpu, scause), cause);
        self.emit(&[0x41, 0xff, 0xe5]); // jmp r13
        self.bytes[skip] = (self.bytes.len() - skip - 1).try_into().unwrap();
    }

    // ECX holds the aligned, wrapped VA. Resolve it before reading the
    // store source so a refill may clobber all volatile registers.
    fn memory(&mut self, backend: Backend, source: Option<u8>, width: u8, signed: bool) {
        self.check_alignment(width, if source.is_some() { 6 } else { 4 });
        if !backend.is_shadow() {
            self.emit(&[0x89, 0xca, 0xc1, 0xea, 12]); // mov edx,ecx; shr edx,12
            self.emit(&[0x89, 0xd0, 0x25]); // mov eax,edx; and eax,mask
            self.imm(backend.entries() as u32 - 1);
            self.emit(&[0xc1, 0xe0, 4, 0x48, 0x01, 0xd8]); // shl eax,4; add rax,rbx
            let tag = if source.is_some() {
                offset_of!(Entry, write)
            } else {
                offset_of!(Entry, read)
            };
            self.emit(&[0xff, 0xc2, 0x39, 0x50, tag as u8]); // inc edx; cmp [rax+tag],edx
            self.emit(&[0x0f, 0x85]); // jne out-of-line refill
            let patch = self.bytes.len();
            self.imm(0);
            self.emit(&[0x48, 0x03, 0x48, offset_of!(Entry, bias) as u8]); // add rcx,[rax+bias]
            self.misses
                .push((patch, self.bytes.len(), source.is_some()));
        }
        if let Some(rs) = source {
            self.emit(&[0x41, 0x8b, 0x47, rs * 4]); // mov eax,[rs]
        }
        if backend.is_shadow() {
            self.emit(&[0x67]); // use the low 4 GiB VA window
        }
        // MOVSX/MOVZX load into EAX. Narrow stores use AL or AX.
        self.emit(match (source.is_some(), width, signed) {
            (true, 1, _) => &[0x88, 0x01],
            (true, 2, _) => &[0x66, 0x89, 0x01],
            (true, 4, _) => &[0x89, 0x01],
            (false, 1, true) => &[0x0f, 0xbe, 0x01],
            (false, 1, false) => &[0x0f, 0xb6, 0x01],
            (false, 2, true) => &[0x0f, 0xbf, 0x01],
            (false, 2, false) => &[0x0f, 0xb7, 0x01],
            (false, 4, _) => &[0x8b, 0x01],
            _ => unreachable!(),
        });
    }

    fn finish(mut self) -> (Vec<u8>, usize) {
        for (patch, resume, store) in std::mem::take(&mut self.misses) {
            let displacement = (self.bytes.len() - patch - 4) as u32;
            self.bytes[patch..patch + 4].copy_from_slice(&displacement.to_le_bytes());
            self.emit(&[0xba]); // mov edx,store
            self.imm(store as u32);
            self.call_helper();
            self.emit(&[0x48, 0x85, 0xc0, 0x75, 3, 0x41, 0xff, 0xe5]); // test rax,rax; jnz ok; jmp r13
            self.emit(&[0x48, 0x89, 0xc1, 0xe9]); // mov rcx,rax; jmp resume
            self.imm((resume as i32 - self.bytes.len() as i32 - 4) as u32);
        }
        (self.bytes, self.words)
    }

    fn jump(&mut self) {
        self.emit(&[0x41, 0xff, 0xe6]); // jmp r14
    }

    fn call_helper(&mut self) {
        // RSP is 16-byte aligned at block entry. Reserve Win64 home space.
        self.emit(&[0x48, 0x83, 0xec, 32, 0x41, 0xff, 0xd4]); // sub rsp,32; call r12
        self.emit(&[0x48, 0x83, 0xc4, 32]); // add rsp,32
    }

    fn jump_ecx(&mut self) {
        self.emit(&[0x41, 0x89, 0x8f]); // mov [r15+pc],ecx
        self.imm(PC as u32);
        self.jump();
    }

    fn link(&mut self, rd: u8, pc: u32) {
        if rd != 0 {
            self.put(rd as usize * 4, pc.wrapping_add(4));
        }
    }

    fn clear(&mut self, backend: Backend) {
        let (table, bytes) = match backend {
            Backend::Shadow => return self.call_helper(),
            Backend::ShadowFull => (SHADOW, SHADOW_SIZE),
            _ => (TLB, backend.entries() * size_of::<Entry>()),
        };
        self.emit(&[0x48, 0xbf]); // mov rdi, table
        self.emit(&((HIGH + table) as u64).to_le_bytes());
        self.emit(&[0xb9]); // mov ecx, entry count
        self.imm((bytes / 8) as u32);
        self.emit(&[0x31, 0xc0, 0xf3, 0x48, 0xab]); // xor eax,eax; rep stosq
    }

    fn flush(&mut self, backend: Backend) {
        self.clear(backend);
        if backend.is_shadow() {
            self.emit(&[0x0f, 0x20, 0xd8, 0x0f, 0x22, 0xd8]); // mov rax,cr3; mov cr3,rax
        }
        self.emit(&[0x41, 0xff, 0x87]); // inc dword ptr [r15+invalidations]
        self.imm(offset_of!(Cpu, invalidations) as u32);
    }
}

// Benchmark prefix for the data-free countdown loop only. No guest fence
// ever skips its CR3 reload.
pub fn clear_prefix(backend: Backend) -> Vec<u8> {
    let mut block = Block::default();
    block.clear(backend);
    block.bytes
}

// Include the terminating word (even an illegal instruction) in the snapshot.
pub fn translate(
    mut pc: u32,
    words: &[u32],
    backend: Backend,
    profile: Profile,
) -> (Vec<u8>, usize) {
    use Instruction::*;
    let mut block = Block::default();
    for &word in words.iter().take(BLOCK_WORDS) {
        block.words += 1;
        let rd = ((word >> 7) & 31) as u8;
        let rs1 = ((word >> 15) & 31) as u8;
        let rs2 = ((word >> 20) & 31) as u8;
        let insn = match (profile, word & 0x7f) {
            (Profile::Supervisor | Profile::Linux, 0x73) => Some(Runtime),
            (_, 0x2f) if profile != Profile::Builtin => Some(Runtime),
            (_, 0x0f) if word >> 12 & 7 == 1 => Some(Runtime),
            _ => decode(word)
                .filter(|i| profile == Profile::Builtin || !matches!(i, SfenceAll | ReadCsr(_))),
        };
        let Some(insn) = insn else {
            // Defer the exception until preceding instructions have run.
            block.trap(pc, 2, word);
            return block.finish();
        };
        // Pass the original instruction in R8D to both refill helpers
        // (Win64 argument 3). The shadow #PF entry preserves it. Never
        // re-fetch potentially modified code when completing MMIO.
        if profile == Profile::Linux && matches!(insn, Load { .. } | Store { .. }) {
            block.emit(&[0x41, 0xb8]);
            block.imm(word);
        }
        match insn {
            Runtime => {
                block.put(PC, pc);
                block.emit(&[0xb9]); // mov ecx,word
                block.imm(word);
                // Win64 home space, call rsi. The helper commits PC or trap
                // state, possibly replacing the entire translation context.
                block.emit(&[0x48, 0x83, 0xec, 32, 0xff, 0xd6, 0x48, 0x83, 0xc4, 32]);
                block.jump();
                return block.finish();
            }
            Lui(value) | Auipc(value) => {
                let base = if matches!(insn, Auipc(_)) { pc } else { 0 };
                if rd != 0 {
                    block.put(rd as usize * 4, base.wrapping_add(value));
                }
            }
            Arithmetic(op, immediate) => {
                block.arithmetic(op, rs1, rs2, immediate);
                block.store_rd(rd);
            }
            Load {
                offset,
                width,
                signed,
            } => {
                block.put(PC, pc);
                block.address(rs1, offset);
                block.memory(backend, None, width, signed); // even for rd=x0
                block.store_rd(rd);
            }
            Store { offset, width } => {
                block.put(PC, pc);
                block.address(rs1, offset);
                block.memory(backend, Some(rs2), width, false);
                if profile != Profile::Builtin {
                    block.put(offset_of!(Cpu, reservation), 0);
                }
            }
            Branch { cc, delta } => {
                let target = pc.wrapping_add_signed(delta);
                block.emit(&[0x41, 0x8b, 0x47, rs1 * 4, 0x41, 0x3b, 0x47, rs2 * 4]); // cmp
                block.emit(&[0xb8]);
                block.imm(target);
                block.emit(&[0xb9]);
                block.imm(pc.wrapping_add(4));
                block.emit(&[0x0f, 0x40 | cc, 0xc8]); // cmovcc ecx,eax
                if target & 3 != 0 {
                    block.put(PC, pc);
                    block.check_alignment(4, 0); // only the selected target can trap
                }
                block.jump_ecx();
                return block.finish();
            }
            Jal(delta) => {
                let target = pc.wrapping_add_signed(delta);
                if target & 3 != 0 {
                    block.trap(pc, 0, target);
                } else {
                    block.link(rd, pc);
                    block.put(PC, target);
                    block.jump();
                }
                return block.finish();
            }
            Jalr(offset) => {
                // Read rs1 before writing rd, even when they alias.
                block.address(rs1, offset);
                block.emit(&[0x83, 0xe1, 0xfe]); // and ecx,-2
                block.put(PC, pc);
                block.check_alignment(4, 0);
                block.link(rd, pc);
                block.jump_ecx();
                return block.finish();
            }
            Fence => {} // one hart, ordinary RAM only
            SfenceAll => block.flush(backend),
            ReadCsr(field) => {
                block.emit(&[0x41, 0x8b, 0x87]); // mov eax, [r15+field]
                block.imm(field as u32);
                block.store_rd(rd);
            }
            Ecall => {
                if profile == Profile::Elf {
                    block.put(PC, pc);
                    block.emit(&[0x41, 0x81, 0x7f, 17 * 4]); // cmp [r15+a7],RESULT_CALL
                    block.imm(RESULT_CALL);
                    block.emit(&[0x75, 4, 0xe6, RESULT, 0x0f, 0x0b]); // jne trap; out; ud2
                }
                block.trap(pc, 9, 0);
                return block.finish();
            }
            Break => {
                if profile == Profile::Builtin {
                    block.put(PC, pc);
                    block.emit(&[0xe6, BREAK, 0x0f, 0x0b]); // out; ud2
                } else {
                    block.trap(pc, 3, pc);
                }
                return block.finish();
            }
        }
        pc = pc.wrapping_add(4);
    }
    block.put(PC, pc);
    block.jump();
    block.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn software_tags_and_page_offsets() {
        for va in [0, 0x4000_0abc, 0xffff_fffc] {
            let pa = 0x7000 + (va as usize & (PAGE - 1));
            let clean = Entry::new(va, pa, false);
            assert_ne!(clean.read, Entry::default().read);
            assert_eq!(clean.write, 0);
            let dirty = Entry::new(va, pa, true);
            assert_eq!(dirty.write, clean.read);
            assert_eq!(dirty.bias + va as u64, (HIGH + RAM + pa) as u64);
            assert_eq!(
                dirty.bias + (va & !0xfff) as u64,
                (HIGH + RAM + 0x7000) as u64
            );
        }
    }

    #[test]
    fn signed_offsets() {
        assert_eq!(
            decode(0xffc5_2603),
            Some(Instruction::Load {
                offset: -4,
                width: 4,
                signed: true
            })
        );
        assert_eq!(
            decode(0xfec5_2e23),
            Some(Instruction::Store {
                offset: -4,
                width: 4
            })
        );
        assert_eq!(decode(0x8000_006f), Some(Instruction::Jal(-1_048_576)));
        assert_eq!(
            decode(0xfe05_98e3),
            Some(Instruction::Branch { cc: 5, delta: -16 })
        );
        assert_eq!(
            decode(0x0000_0463),
            Some(Instruction::Branch { cc: 4, delta: 8 })
        );
    }

    #[test]
    fn both_shadow_fences_unconditionally_reload_cr3_after_clearing() {
        let reload = [0x0f, 0x20, 0xd8, 0x0f, 0x22, 0xd8];
        for backend in [Backend::Shadow, Backend::ShadowFull] {
            let prefix = clear_prefix(backend);
            let (code, _) = translate(CODE_VA, &[0x1200_0073], backend, Profile::Builtin);
            assert!(code.starts_with(&prefix));
            assert!(code[prefix.len()..].starts_with(&reload));
            assert!(!prefix.windows(reload.len()).any(|w| w == reload));
        }
    }

    #[test]
    fn snapshot_includes_exactly_the_translated_words() {
        let nop = 0x13;
        for backend in Backend::ALL {
            let count = |words: &[u32]| translate(CODE_VA, words, backend, Profile::Linux).1;
            assert_eq!(count(&[nop; 70]), 64);
            assert_eq!(count(&[nop; 3]), 3);
            for end in [0x63, 0x6f, 0x67, 0x73, 0x100f, 0xffff_ffff] {
                assert_eq!(count(&[nop, 0x0000_2003, end, nop]), 3);
            }
        }
    }

    #[test]
    fn ends_at_break() {
        for backend in Backend::BENCH {
            let code = |words: &[u32]| translate(CODE_VA, words, backend, Profile::Builtin);
            assert_eq!(code(&[0x0010_0073, 0xffff_ffff]), code(&[0x0010_0073]));
            assert_eq!(code(&[0xffff_ffff, 0x0010_0073]), code(&[0xffff_ffff]));
        }
    }
}
