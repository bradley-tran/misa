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
        if word & 0xfd70_f000 == 0xf550_f000 && (word >> 25 & 1 == 0 || word & 16 == 0) {
            self.pc = self.pc.wrapping_add(4);
            return Ok(()); // PLD
        }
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
                    self.reads[rm] += 1;
                    let target = self.exchange(self.cpu.r[rm])?;
                    if word & 32 != 0 {
                        self.writes[14] += 1;
                        self.cpu.r[14] = next;
                    }
                    next = target;
                }
                0 if word & 0x0fff_0ff0 == 0x016f_0f10 && rm != 15 && dest != 15 => {
                    self.reads[rm] += 1;
                    self.writes[dest] += 1;
                    self.cpu.r[dest] = self.cpu.r[rm].leading_zeros();
                }
                0 if matches!(word >> 20 & 255, 0x10 | 0x14) && word & 0xff0 == 0x90 => {
                    if [src, dest, rm].contains(&15) || src == dest || src == rm {
                        return Err(invalid);
                    }
                    self.reads[src] += 1;
                    let addr = self.cpu.r[src];
                    let byte = word & 0x00400000 != 0;
                    let at = self.checked_address(perms, addr, false, byte)?;
                    self.reads[rm] += 1;
                    self.writes[dest] += 1;
                    let value = self.cpu.r[rm];
                    self.cpu.r[dest] = if byte {
                        std::mem::replace(&mut self.ram[at], value as u8).into()
                    } else {
                        let old = u32::from_le_bytes(self.ram[at..at + 4].try_into().unwrap());
                        self.ram[at..at + 4].copy_from_slice(&value.to_le_bytes());
                        old
                    };
                }
                0 if word & 0xf0 == 0x90 && matches!(word >> 20 & 255, 0..=3 | 8..=15) => {
                    self.product(word, src, dest, rm)?;
                }
                0 if matches!(word & 0xf0, 0xb0 | 0xd0 | 0xf0) => {
                    self.memory(word, perms, &mut next)?;
                }
                0 if matches!(word >> 20 & 255, 0x10 | 0x12 | 0x14 | 0x16) => {
                    self.dsp(word)?;
                }
                0 | 1 => self.compute(word, src, dest, rm, &mut next)?,
                2 | 3 => self.memory(word, perms, &mut next)?,
                4 => self.multiple(word, perms, &mut next)?,
                5 => {
                    let offset = ((word & 0xff_ffff) as i32 ^ 0x80_0000) - 0x80_0000;
                    let blx = word >> 28 == 15;
                    if blx || word & 0x0100_0000 != 0 {
                        self.writes[14] += 1;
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

    fn product(&mut self, w: u32, high: usize, low: usize, rm: usize) -> Result<(), Stop> {
        let rs = (w >> 8 & 15) as usize;
        let wide = w & 0x800000 != 0;
        let add = w & 0x200000 != 0;
        if [rs, rm, high, low].contains(&15) || (wide && low == high) || (!wide && !add && low != 0)
        {
            return Err(Stop::Instruction(w));
        }
        let s = &mut self.cpu;
        let extend = |v: u32| {
            if w & 0x400000 != 0 {
                v as i32 as u64
            } else {
                v as u64
            }
        };
        self.reads[rs] += 1;
        self.reads[rm] += 1;
        let mut value = extend(s.r[rs]).wrapping_mul(extend(s.r[rm]));
        if add {
            self.reads[low] += 1;
            value = value.wrapping_add(s.r[low] as u64);
            if wide {
                self.reads[high] += 1;
                value = value.wrapping_add((s.r[high] as u64) << 32);
            }
        }
        self.writes[high] += 1;
        if wide {
            self.writes[low] += 1;
            s.r[low] = value as u32;
            s.r[high] = (value >> 32) as u32;
        } else {
            value &= u32::MAX as u64;
            s.r[high] = value as u32;
        }
        if w & 0x100000 != 0 {
            s.n = (s.r[high] >> 31) as u8;
            s.z = u8::from(value == 0);
        }
        Ok(())
    }

    fn compute(
        &mut self,
        word: u32,
        src: usize,
        dest: usize,
        rm: usize,
        next: &mut u32,
    ) -> Result<(), Stop> {
        let invalid = Stop::Instruction(word);
        let op = word >> 21 & 15;
        let update = word & 0x0010_0000 != 0;
        if (dest == 15 && update) || (word & 0x0200_0010 == 16 && [src, dest, rm].contains(&15)) {
            return Err(invalid);
        }
        let s = &mut self.cpu;
        let lhs = match op {
            13 | 15 if src != 0 => return Err(invalid),
            13 | 15 => 0,
            8..=11 if !update || dest != 0 => return Err(invalid),
            _ if src == 15 => self.pc.wrapping_add(8),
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
            let value = if rm == 15 {
                self.pc.wrapping_add(8)
            } else {
                self.reads[rm] += 1;
                s.r[rm]
            };
            let kind = word >> 5 & 3;
            if word & 16 == 0 {
                shifted(value, kind, word >> 7 & 31, s.c)
            } else {
                let rs = (word >> 8 & 15) as usize;
                if word & 128 != 0 || rs == 15 {
                    return Err(invalid);
                }
                self.reads[rs] += 1;
                let n = s.r[rs] & 255;
                match (kind, n) {
                    (_, 0) => (value, s.c),
                    (0, 32) => (0, value as u8 & 1),
                    (1, 32) => (0, (value >> 31) as u8),
                    (0 | 1, 33..) => (0, 0),
                    (2, 32..) => shifted(value, 2, 0, s.c),
                    (3, _) => (value.rotate_right(n), (value.rotate_right(n) >> 31) as u8),
                    _ => shifted(value, kind, n, s.c),
                }
            }
        };
        let mut overflow = s.v;
        let result = match op {
            0 | 8 => lhs & rhs,
            1 | 9 => lhs ^ rhs,
            2..=7 | 10 | 11 => {
                let (a, b, c) = match op {
                    2 | 10 => (lhs, !rhs, 1),
                    3 => (rhs, !lhs, 1),
                    5 => (lhs, rhs, s.c),
                    6 => (lhs, !rhs, s.c),
                    7 => (rhs, !lhs, s.c),
                    _ => (lhs, rhs, 0),
                };
                let sum = a as u64 + b as u64 + c as u64;
                carry = (sum >> 32) as u8;
                let signed = a as i32 as i64 + b as i32 as i64 + c as i64;
                overflow = u8::from(signed != sum as i32 as i64);
                sum as u32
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
        if dest == 15 {
            *next = result & !3;
        } else if !(8..=11).contains(&op) {
            self.writes[dest] += 1;
            s.r[dest] = result;
        }
        Ok(())
    }

    fn memory(&mut self, word: u32, perms: &[u8; FLAT_PAGES], next: &mut u32) -> Result<(), Stop> {
        let invalid = Stop::Instruction(word);
        let src = (word >> 16 & 15) as usize;
        let dest = (word >> 12 & 15) as usize;
        let rm = (word & 15) as usize;
        let pre = word & 0x0100_0000 != 0;
        let writeback = !pre || word & 0x0020_0000 != 0;
        let normal = word >> 26 & 1 == 1;
        let bit22 = word & 0x0040_0000 != 0;
        let indexed = if normal { word >> 25 & 1 == 1 } else { !bit22 };
        // (read, bytes transferred, sign extension)
        let kind = (word >> 18 & 4) | (word >> 5 & 3);
        let (load, bytes, signed) = if normal {
            (word & 0x0010_0000 != 0, if bit22 { 1 } else { 4 }, false)
        } else {
            match kind {
                1 => (false, 2, false),
                2 => (true, 8, false),
                3 => (false, 8, false),
                5 => (true, 2, false),
                6 => (true, 1, true),
                7 => (true, 2, true),
                _ => return Err(invalid),
            }
        };
        let unprivileged = !pre && word & 0x0020_0000 != 0;
        #[cfg(test)]
        let managed = self.system.is_some();
        #[cfg(not(test))]
        let managed = false;
        if (unprivileged && (!managed || !normal || dest == 15))
            || (writeback && (src == dest || src == 15 || (bytes == 8 && dest + 1 == src)))
            || (bytes == 8 && (dest >= 14 || dest % 2 == 1))
            || (dest == 15 && !(load && bytes == 4))
        {
            return Err(invalid);
        }
        let offset = if indexed {
            if rm == 15
                || (writeback && rm == src)
                || (normal && word & 16 != 0)
                || (!normal && word & 0xf00 != 0)
            {
                return Err(invalid);
            }
            self.reads[rm] += 1;
            let x = self.cpu.r[rm];
            if normal {
                shifted(x, word >> 5 & 3, word >> 7 & 31, self.cpu.c).0
            } else {
                x
            }
        } else if normal {
            word & 4095
        } else {
            (word & 15) + ((word >> 8 & 15) << 4)
        };
        let base = if src == 15 {
            self.pc.wrapping_add(8)
        } else {
            self.reads[src] += 1;
            self.cpu.r[src]
        };
        let adjusted = if word & 0x0080_0000 == 0 {
            base.wrapping_sub(offset)
        } else {
            base.wrapping_add(offset)
        };
        let addr = if pre { adjusted } else { base };
        // Indexed post-increment saves the adjusted address and reloads
        // the unadjusted base for the memory operation.
        if indexed && !pre {
            self.reads[src] += 1;
        }
        if addr & (bytes - 1) != 0 {
            return Err(Stop::Alignment(addr));
        }
        if bytes == 8 {
            self.access(perms, addr, load, false, dest)?;
            self.access(perms, addr + 4, load, false, dest + 1)?;
        } else if dest == 15 || bytes == 2 || signed {
            let pos = self.checked_address(perms, addr, load, true)?;
            if dest != 15 {
                if load {
                    self.writes[dest] += 1;
                } else {
                    self.reads[dest] += 1;
                }
            }
            if dest == 15 {
                *next = self.exchange(u32::from_le_bytes(
                    self.ram[pos..pos + 4].try_into().unwrap(),
                ))?;
            } else if bytes == 1 {
                self.cpu.r[dest] = self.ram[pos] as i8 as u32;
            } else if load {
                let half = u16::from_le_bytes(self.ram[pos..pos + 2].try_into().unwrap());
                self.cpu.r[dest] = if signed {
                    half as i16 as u32
                } else {
                    half as u32
                };
            } else {
                self.ram[pos..pos + 2].copy_from_slice(&(self.cpu.r[dest] as u16).to_le_bytes());
            }
        } else {
            #[cfg(test)]
            let old = self.system.map(|s| s.control);
            #[cfg(test)]
            if unprivileged {
                self.system.as_mut().unwrap().control = crate::arm_system::USR;
            }
            let result = self.access(perms, addr, load, bytes == 1, dest);
            #[cfg(test)]
            if let Some(control) = old {
                self.system.as_mut().unwrap().control = control;
            }
            result?;
        }
        if writeback {
            if !indexed {
                self.reads[src] += 1;
            }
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
        #[cfg(test)]
        let restore = self.system.is_some() && !self.thumb && word & 0x0050_8000 == 0x0050_8000;
        #[cfg(not(test))]
        let restore = false;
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
        } else {
            if word & 0x0040_0000 != 0 && !restore {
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
            || (list & 0xc000 == 0xc000 && !restore)
            || (!load && list & 0x8000 != 0)
            || (update && list & base_bit != 0 && (load || list & (base_bit - 1) != 0))
        {
            return Err(Stop::Instruction(word));
        }
        let base = self.cpu.r[rn];
        // A base overwritten before the last load is saved once in a
        // temporary. Otherwise each transfer reads the original register.
        let saved = load && list & base_bit != 0 && list >> (rn + 1) != 0;
        if saved {
            self.reads[rn] += 1;
        }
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
            if !saved {
                self.reads[rn] += 1;
            }
            let rd = list.trailing_zeros() as usize;
            list &= list - 1;
            let transfer = if rd == 15 {
                self.checked_address(perms, addr, true, false)
                    .and_then(|pos| {
                        let target = u32::from_le_bytes(self.ram[pos..pos + 4].try_into().unwrap());
                        *next = if restore {
                            target
                        } else {
                            self.exchange(target)?
                        };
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
            self.reads[rn] += 1;
            self.writes[rn] += 1;
            self.cpu.r[rn] = if mode & 1 != 0 {
                base.wrapping_add(size)
            } else {
                bottom
            };
        }
        Ok(())
    }
}

// The three benchmark ELFs are ARM-state only. Independently count block
// boundaries, including untaken conditional branches and page boundaries.
pub fn run_image(image: &crate::elf::ArmImage) -> Result<Expected, String> {
    let mut e = Expected::from_image(image);
    let mut remaining = 0;
    loop {
        let at = e.pc as usize;
        if e.thumb
            || !at.is_multiple_of(4)
            || at >= RAM_SIZE
            || image.permissions[at / PAGE] & FLAT_X == 0
        {
            return Err(format!("invalid benchmark ARM fetch at {at:#x}"));
        }
        if remaining == 0 {
            if e.blocks == BLOCK_LIMIT {
                return Err(format!("interpreter block limit at {at:#x}"));
            }
            e.blocks += 1;
            remaining = BLOCK_WORDS.min((PAGE - at % PAGE) / 4);
        }
        remaining -= 1;
        let word = u32::from_le_bytes(e.ram[at..at + 4].try_into().unwrap());
        match e.instruction(word, &image.permissions) {
            Ok(()) => {}
            Err(Stop::Result(_)) => {
                e.port = RESULT;
                return Ok(e);
            }
            Err(stop) => return Err(format!("benchmark at {at:#x}: {stop}")),
        }
        let branch = match word >> 25 & 7 {
            5 => true,
            4 => word & 0x8000 != 0,
            0..=3 => {
                word >> 12 & 15 == 15 || matches!(word & 0x0fff_fff0, 0x012f_ff10 | 0x012f_ff30)
            }
            _ => false,
        };
        if branch {
            remaining = 0;
        }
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
