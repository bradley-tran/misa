//! Independent scalar interpretation of ARM and Thumb instructions. Count
//! register accesses and record page visits here, outside timed code.
use super::{program::Stop, traces::Trace, *};

mod dsp;
#[cfg(test)]
pub(super) mod supervisor;
#[cfg(test)]
mod thumb;

#[derive(Default)]
pub struct Expected {
    pub cpu: State,
    #[cfg(test)]
    pub system: Option<System>,
    pub ram: Vec<u8>,
    pub pc: u32,
    pub thumb: bool,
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
            || u64::from(self.pc | u32::from(self.thumb)) != ctx.key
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

// The encoding checks and flag calculations here are independent of the
// emitter. Benchmarks use the same operations with unrestricted data RAM.
fn passes(s: &State, cond: u32) -> bool {
    match cond {
        0 => s.z == 1,
        1 => s.z == 0,
        2 => s.c == 1,
        3 => s.c == 0,
        4 => s.n == 1,
        5 => s.n == 0,
        6 => s.v == 1,
        7 => s.v == 0,
        8 => s.c == 1 && s.z == 0,
        9 => s.c == 0 || s.z == 1,
        10 => s.n == s.v,
        11 => s.n != s.v,
        12 => s.z == 0 && s.n == s.v,
        13 => s.z == 1 || s.n != s.v,
        _ => true,
    }
}

fn shifted(value: u32, kind: u32, n: u32, carry: u8) -> (u32, u8) {
    let bit = |i: u32| ((value >> i) & 1) as u8;
    match (kind, n) {
        (0, 0) => (value, carry),
        (0, _) => (value << n, bit(32 - n)),
        (1, 0) => (0, bit(31)),
        (1, _) => (value >> n, bit(n - 1)),
        (2, 0) => (((value as i32) >> 31) as u32, bit(31)),
        (2, _) => (((value as i32) >> n) as u32, bit(n - 1)),
        (_, 0) => ((u32::from(carry) << 31) | (value >> 1), bit(0)),
        _ => (value.rotate_right(n), bit(n - 1)),
    }
}

impl Expected {
    #[cfg(test)]
    pub fn from_image(image: &crate::elf::ArmImage) -> Self {
        let mut cpu = State::default();
        cpu.r[13] = crate::elf::ARM_SP;
        Self {
            cpu,
            pc: image.entry & !1,
            thumb: image.entry & 1 != 0,
            ram: image.ram.clone(),
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub fn step(&mut self, permissions: &[u8; FLAT_PAGES]) -> Option<Stop> {
        if self.system.is_some() {
            return self.supervisor_step(permissions);
        }
        let i = self.pc as usize;
        let alignment = if self.thumb { 2 } else { 4 };
        if !i.is_multiple_of(alignment)
            || i >= self.ram.len()
            || permissions[i / PAGE] & FLAT_X == 0
        {
            return Some(Stop::Fetch);
        }
        if self.thumb {
            let half = u16::from_le_bytes(self.ram[i..i + 2].try_into().unwrap());
            return self.thumb_instruction(half, permissions).err();
        }
        let word = u32::from_le_bytes(self.ram[i..i + 4].try_into().unwrap());
        self.instruction(word, permissions).err()
    }

    fn exchange(&mut self, target: u32) -> Result<u32, Stop> {
        if target & 3 == 2 {
            return Err(Stop::Target(target));
        }
        self.thumb = target & 1 != 0;
        Ok(target & !1)
    }

    fn svc(&self, imm: u32) -> Stop {
        #[cfg(test)]
        if self
            .system
            .is_some_and(|s| s.mode() != crate::arm_system::SVC)
        {
            return Stop::Svc(imm);
        }
        if imm == 0 && self.cpu.r[7] == RESULT_CALL {
            Stop::Result(self.cpu.r[0])
        } else {
            Stop::Svc(imm)
        }
    }

    fn instruction(&mut self, word: u32, perms: &[u8; FLAT_PAGES]) -> Result<(), Stop> {
        self.instructions += 1;
        let invalid = Stop::Instruction(word);
        // BLX immediate is the only supported unconditional extension.
        if word >> 28 == 15 && word >> 25 & 7 != 5 {
            return Err(invalid);
        }
        let mut next = self.pc.wrapping_add(4);
        if passes(&self.cpu, word >> 28) {
            let src = (word >> 16 & 15) as usize;
            let dest = (word >> 12 & 15) as usize;
            let rm = (word & 15) as usize;
            match word >> 25 & 7 {
                0 if matches!(word & 0x0fff_fff0, 0x012f_ff10 | 0x012f_ff30) && rm < 15 => {
                    let target = self.exchange(self.cpu.r[rm])?;
                    if word & 32 != 0 {
                        self.cpu.r[14] = next;
                    }
                    next = target;
                }
                0 if matches!(word >> 20 & 255, 0x10 | 0x12 | 0x14 | 0x16) => {
                    self.cpu.dsp(word)?;
                }
                0 | 1 => self.compute(word, src, dest, rm)?,
                2 if word & 0x0fff_ffff == 0x049d_f004 => {
                    self.multiple(word, perms, &mut next)?;
                }
                2 | 3 => self.memory(word, src, dest, rm, perms)?,
                4 => self.multiple(word, perms, &mut next)?,
                5 => {
                    let offset = ((word & 0xff_ffff) as i32 ^ 0x80_0000) - 0x80_0000;
                    let blx = word >> 28 == 15;
                    if blx || word & 0x0100_0000 != 0 {
                        self.cpu.r[14] = next;
                    }
                    next = self.pc.wrapping_add(8).wrapping_add_signed(offset * 4);
                    if blx {
                        self.thumb = true;
                        next = next.wrapping_add((word >> 24 & 1) * 2);
                    }
                }
                7 if word & 0x0100_0000 != 0 => return Err(self.svc(word & 0xff_ffff)),
                _ => return Err(invalid),
            }
        }
        self.pc = next;
        Ok(())
    }

    fn compute(&mut self, word: u32, src: usize, dest: usize, rm: usize) -> Result<(), Stop> {
        let invalid = Stop::Instruction(word);
        let op = word >> 21 & 15;
        let update = word & 0x0010_0000 != 0;
        if src == 15 || dest == 15 {
            return Err(invalid);
        }
        let s = &mut self.cpu;
        let lhs = match op {
            13 | 15 if src != 0 => return Err(invalid),
            13 | 15 => 0,
            8 | 10 if !update || dest != 0 => return Err(invalid),
            _ => {
                self.reads[src] += 1;
                s.r[src]
            }
        };
        let (rhs, mut carry) = if word & 0x0200_0000 != 0 {
            let n = (word >> 7) & 30;
            let val = (word & 255).rotate_right(n);
            (val, if n == 0 { s.c } else { (val >> 31) as u8 })
        } else {
            if rm == 15 || word & 16 != 0 {
                return Err(invalid);
            }
            self.reads[rm] += 1;
            shifted(s.r[rm], word >> 5 & 3, word >> 7 & 31, s.c)
        };
        let mut overflow = s.v;
        let result = match op {
            0 | 8 => lhs & rhs,
            1 => lhs ^ rhs,
            2 | 10 => {
                carry = u8::from(lhs >= rhs);
                overflow = u8::from((lhs as i32).checked_sub(rhs as i32).is_none());
                lhs.wrapping_sub(rhs)
            }
            4 => {
                carry = u8::from(lhs.checked_add(rhs).is_none());
                overflow = u8::from((lhs as i32).checked_add(rhs as i32).is_none());
                lhs.wrapping_add(rhs)
            }
            12 => lhs | rhs,
            13 => rhs,
            14 => lhs & !rhs,
            15 => !rhs,
            _ => return Err(invalid),
        };
        if update {
            s.n = (result >> 31) as u8;
            s.z = u8::from(result == 0);
            s.c = carry;
            s.v = overflow;
        }
        if op != 8 && op != 10 {
            self.writes[dest] += 1;
            s.r[dest] = result;
        }
        Ok(())
    }

    fn memory(
        &mut self,
        word: u32,
        src: usize,
        dest: usize,
        rm: usize,
        perms: &[u8; FLAT_PAGES],
    ) -> Result<(), Stop> {
        let invalid = Stop::Instruction(word);
        let load = word & 0x0010_0000 != 0;
        let byte = word & 0x0040_0000 != 0;
        let pre = word & 0x0100_0000 != 0;
        let writeback = match (pre, word & 0x0020_0000 != 0) {
            (false, true) => return Err(invalid),
            (true, false) => false,
            _ => true,
        };
        if dest == 15 || (writeback && (src == dest || src == 15)) {
            return Err(invalid);
        }
        let r = &mut self.cpu.r;
        let offset = if word & 0x0200_0000 == 0 {
            word & 0xfff
        } else {
            if writeback || src == 15 || word & 0xff0 != 0 || rm == 15 {
                return Err(invalid);
            }
            self.reads[rm] += 1;
            r[rm]
        };
        let base = if src == 15 {
            if !load {
                return Err(invalid);
            }
            self.pc.wrapping_add(8)
        } else {
            self.reads[src] += 1;
            r[src]
        };
        let adjusted = if word & 0x0080_0000 == 0 {
            base.wrapping_sub(offset)
        } else {
            base.wrapping_add(offset)
        };
        let addr = if pre { adjusted } else { base };
        self.access(perms, addr, load, byte, dest)?;
        if writeback {
            self.reads[src] += 1; // generated update re-reads the base
            self.writes[src] += 1;
            self.cpu.r[src] = adjusted;
        }
        Ok(())
    }

    fn checked_address(
        &mut self,
        perms: &[u8; FLAT_PAGES],
        addr: u32,
        load: bool,
        byte: bool,
    ) -> Result<usize, Stop> {
        if !byte && addr & 3 != 0 {
            return Err(Stop::Alignment(addr));
        }
        #[cfg(test)]
        if let Some(sys) = &mut self.system {
            return supervisor::translate(&self.ram, sys, addr, !load).map_err(|fsr| {
                sys.cp.dfsr = fsr;
                if load {
                    Stop::Read(addr)
                } else {
                    Stop::Write(addr)
                }
            });
        }
        let pos = addr as usize;
        let page = pos / PAGE;
        let flags = perms.get(page).copied().unwrap_or(0);
        if load && flags & FLAT_R == 0 {
            return Err(Stop::Read(addr));
        }
        if !load && flags & FLAT_W == 0 {
            return Err(Stop::Write(addr));
        }
        self.pages.push(page);
        Ok(pos)
    }

    fn access(
        &mut self,
        perms: &[u8; FLAT_PAGES],
        addr: u32,
        load: bool,
        byte: bool,
        dest: usize,
    ) -> Result<(), Stop> {
        let pos = self.checked_address(perms, addr, load, byte)?;
        let r = &mut self.cpu.r;
        if load {
            self.writes[dest] += 1;
            r[dest] = if byte {
                self.ram[pos].into()
            } else {
                u32::from_le_bytes(self.ram[pos..pos + 4].try_into().unwrap())
            };
        } else {
            self.reads[dest] += 1;
            if byte {
                self.ram[pos] = r[dest] as u8;
            } else {
                self.ram[pos..pos + 4].copy_from_slice(&r[dest].to_le_bytes());
            }
        }
        Ok(())
    }

    fn multiple(
        &mut self,
        word: u32,
        perms: &[u8; FLAT_PAGES],
        next: &mut u32,
    ) -> Result<(), Stop> {
        // Decode each form independently of the JIT. The mode is the ARM
        // P:U pair (DA, IA, DB, IB), including for Thumb's implicit modes.
        let (rn, mut list, load, update, mode) = if self.thumb {
            let load = word & 0x800 != 0;
            let mut list = word as u8 as u16;
            if word >> 12 == 12 {
                let rn = (word >> 8 & 7) as usize;
                (rn, list, load, !load || list & (1 << rn) == 0, 1)
            } else {
                if word & 256 != 0 {
                    list |= if load { 0x8000 } else { 0x4000 };
                }
                (13, list, load, true, if load { 1 } else { 2 })
            }
        } else if word & 0x0fff_ffff == 0x049d_f004 {
            (13, 0x8000, true, true, 1) // LDR pc,[sp],#4
        } else {
            if word & 0x0040_0000 != 0 {
                return Err(Stop::Instruction(word));
            }
            (
                (word >> 16 & 15) as usize,
                word as u16,
                word & 0x0010_0000 != 0,
                word & 0x0020_0000 != 0,
                word >> 23 & 3,
            )
        };
        let base_bit = 1u16 << rn;
        if rn == 15
            || list == 0
            || list & 0xc000 == 0xc000
            || (!load && list & 0x8000 != 0)
            || (update && list & base_bit != 0 && (load || list & (base_bit - 1) != 0))
        {
            return Err(Stop::Instruction(word));
        }
        let base = self.cpu.r[rn];
        let size = list.count_ones() * 4;
        let bottom = base.wrapping_sub(size);
        let mut addr = match mode {
            0 => bottom.wrapping_add(4),
            1 => base,
            2 => bottom,
            3 => base.wrapping_add(4),
            _ => unreachable!(),
        };
        while list != 0 {
            let rd = list.trailing_zeros() as usize;
            list &= list - 1;
            let transfer = if rd == 15 {
                self.checked_address(perms, addr, true, false)
                    .and_then(|pos| {
                        let target = u32::from_le_bytes(self.ram[pos..pos + 4].try_into().unwrap());
                        *next = self.exchange(target)?;
                        Ok(())
                    })
            } else {
                self.access(perms, addr, load, false, rd)
            };
            #[cfg(test)]
            if transfer.is_err() && self.system.is_some() {
                self.cpu.r[rn] = base;
            }
            transfer?;
            addr = addr.wrapping_add(4);
        }
        if update {
            self.cpu.r[rn] = if mode & 1 != 0 {
                base.wrapping_add(size)
            } else {
                bottom
            };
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
        ..Expected::default()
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
        if (instr >> 25) & 7 == 5 {
            remaining = 0;
        }
        if let Err(stop) = e.instruction(instr, &[FLAT_R | FLAT_W; FLAT_PAGES]) {
            e.fault = match stop {
                Stop::Read(va) => (READ_FAULT, va),
                Stop::Write(va) => (WRITE_FAULT, va),
                Stop::Alignment(va) => (ALIGN_FAULT, va),
                _ => panic!("unexpected trace stop {stop}"),
            };
            e.port = TRAP;
            return e;
        }
    }
}
