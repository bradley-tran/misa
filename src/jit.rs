//! A small RV32-to-x64 basic block translator. R15 points to Cpu and
//! R14 holds the runtime dispatcher and R13 the trap entry. RBX points
//! to the software TLB and R12 holds its Win64 refill function.
//! Guest registers live in Cpu between instructions, including on faults.
use crate::abi::*;
use std::mem::offset_of;

#[derive(Debug, PartialEq)]
enum Instruction {
    Lui(u32),
    Addi(i32),
    Add,
    Lw(i32),
    Sw(i32),
    Branch { equal: bool, delta: i32 },
    ReadCsr(usize),
    SfenceAll,
    Break,
}

fn decode(word: u32) -> Option<Instruction> {
    let i = (word as i32) >> 20;
    let s = (i & !31) | ((word >> 7) & 31) as i32;
    let b = (s & !0x801) | ((s & 1) << 11);
    Some(match (word & 0x7f, (word >> 12) & 7) {
        (0x37, _) => Instruction::Lui(word & !0xfff),
        (0x13, 0) => Instruction::Addi(i),
        (0x33, 0) if word >> 25 == 0 => Instruction::Add,
        (0x03, 2) => Instruction::Lw(i),
        (0x23, 2) => Instruction::Sw(s),
        (0x63, f @ (0 | 1)) => Instruction::Branch {
            equal: f == 0,
            delta: b,
        },
        _ if word == 0x1200_0073 => Instruction::SfenceAll,
        (0x73, 2) if word >> 15 & 31 == 0 => Instruction::ReadCsr(match word >> 20 {
            0x141 => offset_of!(Cpu, sepc),
            0x142 => offset_of!(Cpu, scause),
            0x143 => offset_of!(Cpu, stval),
            _ => return None,
        }),
        _ if word == 0x0010_0073 => Instruction::Break,
        _ => return None,
    })
}

#[derive(Default)]
struct Block {
    bytes: Vec<u8>,
    misses: Vec<(usize, usize, bool)>,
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

    fn address(&mut self, rs1: u8, displacement: i32, store: bool) {
        self.emit(&[0x41, 0x8b, 0x4f, rs1 * 4]); // mov ecx, [r15+4*rs1]
        if displacement != 0 {
            self.emit(&[0x81, 0xc1]); // add ecx, imm32 (RV32 wrapping)
            self.imm(displacement as u32);
        }
        // Trap before the native instruction can perform a split access.
        self.emit(&[0xf6, 0xc1, 3, 0x74, 0]); // test cl,3; jz aligned
        let skip = self.bytes.len() - 1;
        self.emit(&[0x41, 0x89, 0x8f]);
        self.imm(offset_of!(Cpu, stval) as u32);
        self.put(offset_of!(Cpu, scause), if store { 6 } else { 4 });
        self.emit(&[0x41, 0xff, 0xe5]); // jmp r13
        self.bytes[skip] = (self.bytes.len() - skip - 1).try_into().unwrap();
    }

    // ECX holds the aligned, wrapped VA. Resolve it before reading the
    // store source so a refill may clobber all volatile registers.
    fn memory(&mut self, backend: Backend, source: Option<u8>) {
        if backend != Backend::Shadow {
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
        if backend == Backend::Shadow {
            self.emit(&[0x67]); // use the low 4 GiB VA window
        }
        self.emit(&[if source.is_some() { 0x89 } else { 0x8b }, 0x01]); // mov [rcx],eax or mov eax,[rcx]
    }

    fn finish(mut self) -> Vec<u8> {
        for (patch, resume, store) in std::mem::take(&mut self.misses) {
            let displacement = (self.bytes.len() - patch - 4) as u32;
            self.bytes[patch..patch + 4].copy_from_slice(&displacement.to_le_bytes());
            self.emit(&[0xba]); // mov edx,store
            self.imm(store as u32);
            // RSP is 16-byte aligned at block entry. Reserve Win64 home space.
            self.emit(&[0x48, 0x83, 0xec, 32, 0x41, 0xff, 0xd4]); // sub rsp,32; call r12
            self.emit(&[0x48, 0x83, 0xc4, 32]); // add rsp,32
            self.emit(&[0x48, 0x85, 0xc0, 0x75, 3, 0x41, 0xff, 0xe5]); // test rax,rax; jnz ok; jmp r13
            self.emit(&[0x48, 0x89, 0xc1, 0xe9]); // mov rcx,rax; jmp resume
            self.imm((resume as i32 - self.bytes.len() as i32 - 4) as u32);
        }
        self.bytes
    }

    fn jump(&mut self) {
        self.emit(&[0x41, 0xff, 0xe6]); // jmp r14
    }

    fn clear(&mut self, backend: Backend) {
        let (table, bytes) = match backend {
            Backend::Shadow => (SHADOW, SHADOW_SIZE),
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
        if backend == Backend::Shadow {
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

pub fn translate(mut pc: u32, words: &[u32], backend: Backend) -> Result<Vec<u8>, String> {
    let mut block = Block::default();
    for &word in words.iter().take(64) {
        let rd = ((word >> 7) & 31) as u8;
        let rs1 = ((word >> 15) & 31) as u8;
        let rs2 = ((word >> 20) & 31) as u8;
        let insn = decode(word)
            .ok_or_else(|| format!("unsupported instruction {word:#010x} at {pc:#010x}"))?;
        match insn {
            Instruction::Lui(value) => {
                block.emit(&[0xb8]); // mov eax,imm32
                block.imm(value);
                block.store_rd(rd);
            }
            Instruction::Addi(imm) => {
                block.emit(&[0x41, 0x8b, 0x47, rs1 * 4, 0x05]); // mov eax,[rs1]; add eax,imm32
                block.imm(imm as u32);
                block.store_rd(rd);
            }
            Instruction::Add => {
                block.emit(&[0x41, 0x8b, 0x47, rs1 * 4, 0x41, 0x03, 0x47, rs2 * 4]);
                block.store_rd(rd);
            }
            Instruction::Lw(imm) => {
                block.put(PC, pc);
                block.address(rs1, imm, false);
                block.memory(backend, None); // even for rd=x0
                block.store_rd(rd);
            }
            Instruction::Sw(imm) => {
                block.put(PC, pc);
                block.address(rs1, imm, true);
                block.memory(backend, Some(rs2));
            }
            Instruction::Branch { equal, delta } => {
                block.emit(&[0x41, 0x8b, 0x47, rs1 * 4, 0x41, 0x3b, 0x47, rs2 * 4]); // cmp
                block.emit(&[0xb8]);
                block.imm(pc.wrapping_add(4));
                block.emit(&[0xb9]);
                block.imm(pc.wrapping_add_signed(delta));
                block.emit(&[0x0f, if equal { 0x44 } else { 0x45 }, 0xc1]); // cmov[e/ne] eax,ecx
                block.emit(&[0x41, 0x89, 0x87]);
                block.imm(PC as u32);
                block.jump();
                return Ok(block.finish());
            }
            Instruction::SfenceAll => block.flush(backend),
            Instruction::ReadCsr(field) => {
                block.emit(&[0x41, 0x8b, 0x87]); // mov eax, [r15+field]
                block.imm(field as u32);
                block.store_rd(rd);
            }
            Instruction::Break => {
                block.put(PC, pc);
                block.emit(&[0xe6, BREAK, 0x0f, 0x0b]); // out; ud2
                return Ok(block.finish());
            }
        }
        pc = pc.wrapping_add(4);
    }
    block.put(PC, pc);
    block.jump();
    Ok(block.finish())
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
        assert_eq!(decode(0xffc5_2603), Some(Instruction::Lw(-4)));
        assert_eq!(decode(0xfec5_2e23), Some(Instruction::Sw(-4)));
        assert_eq!(
            decode(0xfe05_98e3),
            Some(Instruction::Branch {
                equal: false,
                delta: -16
            })
        );
        assert_eq!(
            decode(0x0000_0463),
            Some(Instruction::Branch {
                equal: true,
                delta: 8
            })
        );
    }

    #[test]
    fn ends_at_break() {
        for backend in Backend::ALL {
            assert!(translate(CODE_VA, &[0x0010_0073, 0xffff_ffff], backend).is_ok());
            assert!(translate(CODE_VA, &[0xffff_ffff], backend).is_err());
        }
    }
}
