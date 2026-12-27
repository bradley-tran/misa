//! Independent scalar interpretation of the benchmark encodings. Count
//! register accesses and record page visits here, outside timed code.
use super::{traces::Trace, *};

pub struct Expected {
    pub cpu: State,
    pub ram: Vec<u8>,
    pub pc: u32,
    pub port: u8,
    pub fault: (u32, u32),
    pub blocks: u32,
    pub instructions: u64,
    pub reads: [u64; 15],
    pub writes: [u64; 15],
    pages: Vec<usize>,
}

impl Expected {
    pub fn refills(&self, backend: Backend) -> [u32; 2] {
        let mut slots = vec![
            usize::MAX;
            if backend.is_shadow() {
                RAM_SIZE / PAGE
            } else {
                backend.entries()
            }
        ];
        std::array::from_fn(|_| {
            let mut misses = 0;
            for &page in &self.pages {
                let index = page % slots.len();
                if slots[index] != page {
                    slots[index] = page;
                    misses += 1;
                }
            }
            misses
        })
    }

    pub fn verify(&self, vm: &mut FlatVm, port: u8) -> Result<(), String> {
        let ctx = *vm.context();
        let cpu = *state(vm);
        if self.cpu != cpu
            || self.pc as u64 != ctx.key
            || self.port != port
            || (ctx.fault_kind, ctx.fault_va) != self.fault
            || ctx.left != 0
        {
            return Err(format!(
                "expected {:?} pc={:#x} port={:#x} fault={:?}, got {cpu:?} {ctx:?} port={port:#x}",
                self.cpu, self.pc, self.port, self.fault
            ));
        }
        if vm.ram() != self.ram {
            let at = vm
                .ram()
                .iter()
                .zip(&self.ram)
                .position(|(a, b)| a != b)
                .unwrap();
            return Err(format!("RAM mismatch at {at:#x}"));
        }
        Ok(())
    }
}

pub fn run(trace: &Trace, limit: usize) -> Expected {
    let mut e = Expected {
        cpu: trace.input,
        ram: trace.ram.clone(),
        pc: BASE,
        port: BREAK,
        fault: (0, 0),
        blocks: 0,
        instructions: 0,
        reads: [0; 15],
        writes: [0; 15],
        pages: Vec::new(),
    };
    let mut remaining = 0;
    loop {
        if remaining == 0 {
            e.blocks += 1;
            remaining = limit;
        }
        remaining -= 1;
        assert!(e.blocks < 10_000_000, "unbounded benchmark");
        let instr = trace.words[((e.pc - BASE) / 4) as usize];
        if instr == STOP {
            return e;
        }
        e.instructions += 1;
        let mut next = e.pc + 4;
        let pass = match instr >> 28 {
            0 => e.cpu.z == 1,
            1 => e.cpu.z == 0,
            2 => e.cpu.c == 1,
            3 => e.cpu.c == 0,
            14 => true,
            _ => panic!("unsupported predicate"),
        };
        if (instr >> 25) & 7 == 5 {
            remaining = 0;
        }
        if pass {
            let a = (instr >> 16 & 15) as usize;
            let d = (instr >> 12 & 15) as usize;
            let b = (instr & 15) as usize;
            let s = &mut e.cpu;
            match instr >> 26 & 3 {
                0 => {
                    let x = s.r[a];
                    e.reads[a] += 1;
                    let opcode = (instr >> 21) & 15;
                    let y = if instr & (1 << 25) == 0 {
                        e.reads[b] += 1;
                        s.r[b]
                    } else {
                        instr & 255
                    };
                    if opcode == 8 {
                        let result = x & y;
                        s.n = (result >> 31) as u8;
                        s.z = u8::from(result == 0);
                    } else {
                        s.r[d] = match opcode {
                            1 => x ^ y,
                            2 => {
                                let result = x.wrapping_sub(y);
                                s.n = (result >> 31) as u8;
                                s.z = u8::from(result == 0);
                                s.c = u8::from(x >= y);
                                s.v = u8::from((x as i32).checked_sub(y as i32).is_none());
                                result
                            }
                            4 => x.wrapping_add(y),
                            _ => panic!("unsupported ALU"),
                        };
                        e.writes[d] += 1;
                    }
                }
                1 => {
                    let addr = s.r[a];
                    let load = instr & (1 << 20) != 0;
                    e.reads[a] += 1;
                    if addr & 3 != 0 || addr as usize >= RAM_SIZE {
                        e.fault = (
                            if addr & 3 != 0 {
                                ALIGN_FAULT
                            } else if load {
                                READ_FAULT
                            } else {
                                WRITE_FAULT
                            },
                            addr,
                        );
                        e.port = TRAP;
                        return e;
                    }
                    let pos = addr as usize;
                    e.pages.push(pos / PAGE);
                    let word = &mut e.ram[pos..pos + 4];
                    if load {
                        s.r[d] = u32::from_le_bytes(word.try_into().unwrap());
                        e.writes[d] += 1;
                    } else {
                        word.copy_from_slice(&s.r[d].to_le_bytes());
                        e.reads[d] += 1;
                    }
                    if instr & (1 << 24) == 0 {
                        s.r[a] = addr.wrapping_add(instr & 0xfff);
                        e.reads[a] += 1; // generated post-index update re-reads base
                        e.writes[a] += 1;
                    }
                }
                2 => {
                    let offset = ((instr & 0xff_ffff) as i32 ^ 0x80_0000) - 0x80_0000;
                    next = (e.pc + 8).wrapping_add_signed(offset * 4);
                }
                _ => panic!("unsupported encoding"),
            }
        }
        e.pc = next;
    }
}
