//! Oracle for supervisor tests. Decode the descriptor bytes directly, with
//! no shared walker, cache, exception helpers or system instruction decoder.
use super::*;
use crate::arm_system::{ABT, Cp15, SVC, UND, USR};

pub(in crate::arm) fn translate(
    ram: &[u8],
    sys: &System,
    va: u32,
    store: bool,
) -> Result<usize, u32> {
    let read = |at: usize| {
        ram.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    let cp = &sys.cp;
    let va = va as usize;
    let mut pa = va;
    if cp.c1 & 1 != 0 {
        let desc = read((cp.ttbr as usize / 16384) * 16384 + 4 * (va / 0x100000)).ok_or(12u32)?;
        let domain = (desc / 32) % 16;
        let domain_bits = domain * 16;
        let (len, permissions, fault) = match desc % 4 {
            0 => return Err(5),
            2 => {
                pa = (desc as usize / 0x100000) * 0x100000;
                (0x100000, (desc >> 10) % 4, domain_bits)
            }
            kind => {
                let (bytes, granule) = if kind == 1 {
                    (1024, 4096)
                } else {
                    (4096, 1024)
                };
                let offset = (va % 0x100000) / granule * 4;
                let leaf =
                    read((desc as usize / bytes) * bytes + offset).ok_or(domain_bits + 14)?;
                let size = match leaf % 4 {
                    1 => 65536,
                    2 => 4096,
                    3 if kind == 3 => 1024,
                    _ => return Err(domain_bits + 7),
                };
                pa = (leaf as usize / size) * size;
                let ap = (leaf >> 4) & 255;
                let index = if size == 1024 {
                    0
                } else {
                    va % size / (size / 4)
                };
                (size, (ap >> (2 * index)) % 4, domain_bits + 2)
            }
        };
        pa += va % len;
        match (cp.domains >> (2 * domain)) % 4 {
            0 | 2 => return Err(fault + 9),
            1 => {
                // Bits 0..3 denote privileged read/write, user read/write.
                let rights = match permissions {
                    0 => [0, 1, 5, 0][(cp.c1 as usize / 256) % 4],
                    1 => 3,
                    2 => 7,
                    _ => 15,
                };
                let bit = 2 * usize::from(sys.control & 31 == USR) + usize::from(store);
                if rights & (1 << bit) == 0 {
                    return Err(fault + 13);
                }
            }
            _ => {}
        }
    }
    if pa < ram.len() { Ok(pa) } else { Err(8) }
}

fn slot(mode: u32) -> Option<usize> {
    match mode & 31 {
        16 | 31 => Some(0),
        17..=19 => Some((mode & 3) as usize),
        23 => Some(4),
        27 => Some(5),
        _ => None,
    }
}

impl Expected {
    pub(in crate::arm) fn supervisor(image: &crate::elf::ArmImage) -> Self {
        Self {
            ram: image.ram.clone(),
            pc: image.entry & !1,
            thumb: image.entry & 1 != 0,
            system: Some(System {
                control: 0xd3,
                cp: Cp15 {
                    c1: 0x7a,
                    ..Default::default()
                },
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn cpsr(&self) -> u32 {
        let s = self.cpu;
        let flags = [s.n, s.z, s.c, s.v, s.q]
            .into_iter()
            .fold(0u32, |n, b| n * 2 + u32::from(b));
        self.system.unwrap().control + u32::from(self.thumb) * 32 + (flags << 27)
    }

    fn restore(&mut self, word: u32) {
        let sys = self.system.as_mut().unwrap();
        let a = slot(sys.control).unwrap();
        let b = slot(word).unwrap();
        if a != b {
            sys.sp_lr[a] = [self.cpu.r[13], self.cpu.r[14]];
            [self.cpu.r[13], self.cpu.r[14]] = sys.sp_lr[b];
            sys.sp_lr[b] = [0; 2];
            if a == 1 || b == 1 {
                for i in 0..5 {
                    std::mem::swap(&mut self.cpu.r[i + 8], &mut sys.high[i]);
                }
            }
        }
        sys.control = word & 0xdf;
        self.thumb = word & 32 != 0;
        let s = &mut self.cpu;
        [s.n, s.z, s.c, s.v, s.q] = std::array::from_fn(|i| ((word >> (31 - i)) & 1) as u8);
    }

    pub(super) fn supervisor_fetch(&mut self, addr: u32) -> Result<usize, Stop> {
        let sys = self.system.as_mut().unwrap();
        translate(&self.ram, sys, addr, false).map_err(|fsr| {
            sys.cp.ifsr = fsr;
            Stop::Fetch
        })
    }

    pub(super) fn supervisor_step(&mut self, perms: &[u8; FLAT_PAGES]) -> Option<Stop> {
        let before = self.cpsr();
        let pc = self.pc;
        let next = pc.wrapping_add(if self.thumb { 2 } else { 4 });
        let err = self.supervisor_op(perms).err()?;
        let sys = self.system.as_mut().unwrap();
        let (mode, vector, lr) = match err {
            Stop::Instruction(_) | Stop::Target(_) => (UND, 4, next),
            Stop::Svc(_) => (SVC, 8, next),
            Stop::Fetch => (ABT, 12, pc.wrapping_add(4)),
            Stop::Read(va) | Stop::Write(va) | Stop::Alignment(va) => {
                sys.cp.far = va;
                if matches!(err, Stop::Alignment(_)) {
                    sys.cp.dfsr = 1;
                }
                (ABT, 16, pc.wrapping_add(8))
            }
            other => return Some(other),
        };
        sys.saved[slot(mode).unwrap()] = before;
        self.pc = vector + if sys.cp.c1 & 8192 != 0 { 0xffff0000 } else { 0 };
        self.restore((before & 0xf8000040) | 128 | mode);
        self.cpu.r[14] = lr;
        None
    }

    fn supervisor_op(&mut self, perms: &[u8; FLAT_PAGES]) -> Result<(), Stop> {
        let at = self.supervisor_fetch(self.pc)?;
        if self.thumb {
            let half = u16::from_le_bytes(self.ram[at..at + 2].try_into().unwrap());
            return self.thumb_instruction(half, perms);
        }
        let word = u32::from_le_bytes(self.ram[at..at + 4].try_into().unwrap());
        if word >> 28 == 15 || !passes(&self.cpu, word >> 28) {
            return self.instruction(word, perms);
        }
        let invalid = Stop::Instruction(word);
        let rd = ((word >> 12) & 15) as usize;
        let status = self.cpsr();
        let bank = slot(status).unwrap();
        let saved = word & 0x400000 != 0;
        let op = word >> 20 & 255;
        let immediate = (word & 255).rotate_right(2 * ((word >> 8) & 15));
        match op {
            0x80..=0x9f if saved && word & 0x8000 == 0 => {
                let rn = (word >> 16 & 15) as usize;
                let list = word & 0x7fff;
                if bank == 0 || rn == 15 || list == 0 || op & 2 != 0 {
                    return Err(invalid);
                }
                let base = self.cpu.r[rn];
                let load = op & 1 != 0;
                let up = op & 8 != 0;
                let mut va = if up {
                    base
                } else {
                    base.wrapping_sub(4 * list.count_ones())
                };
                if up == (op & 16 != 0) {
                    va = va.wrapping_add(4);
                }
                for r in 0..15 {
                    if list & (1 << r) == 0 {
                        continue;
                    }
                    let at = match self.checked_address(perms, va, load, false) {
                        Ok(at) => at,
                        Err(e) => {
                            self.cpu.r[rn] = base;
                            return Err(e);
                        }
                    };
                    let sys = self.system.as_mut().unwrap();
                    let reg = match r {
                        13..=14 => &mut sys.sp_lr[0][r - 13],
                        8..=12 if bank == 1 => &mut sys.high[r - 8],
                        _ => &mut self.cpu.r[r],
                    };
                    if load {
                        *reg = u32::from_le_bytes(self.ram[at..at + 4].try_into().unwrap());
                    } else {
                        self.ram[at..at + 4].copy_from_slice(&reg.to_le_bytes());
                    }
                    va = va.wrapping_add(4);
                }
            }
            0x80..=0x9f if word & 0x0050_8000 == 0x0050_8000 => {
                if bank == 0 {
                    return Err(invalid);
                }
                let psr = self.system.unwrap().saved[bank];
                let mut target = 0;
                self.multiple(word, perms, &mut target)?;
                slot(psr).ok_or(invalid)?;
                self.restore(psr);
                self.pc = target & if self.thumb { !1 } else { !3 };
                return Ok(());
            }
            0x1b | 0x25
                if (op == 0x1b && word & 0xfffff == 0x0f00e)
                    || (op == 0x25 && word >> 12 & 255 == 0xef) =>
            {
                if bank == 0 {
                    return Err(invalid);
                }
                let delta = if op == 0x25 { immediate } else { 0 };
                let target = self.cpu.r[14].wrapping_sub(delta);
                let psr = self.system.unwrap().saved[bank];
                slot(psr).ok_or(invalid)?;
                self.restore(psr);
                self.pc = target & if self.thumb { !1 } else { !3 };
                return Ok(());
            }
            0x10 | 0x14 if word & 0xf0fff == 0xf0000 => {
                if rd == 15 || (saved && bank == 0) {
                    return Err(invalid);
                }
                self.cpu.r[rd] = if saved {
                    self.system.unwrap().saved[bank]
                } else {
                    status
                };
            }
            0x12 | 0x16 | 0x32 | 0x36 if rd == 15 && (op >= 0x30 || word & 0xff0 == 0) => {
                if saved && bank == 0 {
                    return Err(invalid);
                }
                let value = if op >= 0x30 {
                    immediate
                } else {
                    *self.cpu.r.get((word & 15) as usize).ok_or(invalid)?
                };
                let mut dest = if saved {
                    self.system.unwrap().saved[bank]
                } else {
                    status
                };
                if word & 0x80000 != 0 {
                    dest = (dest & 0x07ffffff) | (value & 0xf8000000);
                }
                if word & 0x10000 != 0 && status & 31 != USR {
                    dest = (dest & !255) | (value & 255);
                }
                if saved {
                    self.system.as_mut().unwrap().saved[bank] = dest;
                } else {
                    slot(dest).ok_or(invalid)?;
                    if dest & 32 != 0 {
                        return Err(invalid);
                    }
                    self.restore(dest);
                }
            }
            0xe0 | 0xe1 if word & 0xf10 == 0xf10 => {
                let reg = (word >> 16 & 15) * 256 + (word & 15) * 16 + (word >> 5 & 7);
                if status & 31 == USR {
                    return Err(invalid);
                }
                let cp = &mut self.system.as_mut().unwrap().cp;
                if rd == 15 {
                    if op != 0xe1 || !matches!(reg, 0x7a3 | 0x7e3) {
                        return Err(invalid);
                    }
                    [self.cpu.n, self.cpu.z, self.cpu.c, self.cpu.v] = [0, 1, 0, 0];
                } else if op == 0xe1 {
                    self.cpu.r[rd] = match reg {
                        0 => 0x41069265,
                        1 => 0x01dd20d2,
                        0x100 => cp.c1,
                        0x200 => cp.ttbr,
                        0x300 => cp.domains,
                        0x500 => cp.dfsr,
                        0x501 => cp.ifsr,
                        0x600 => cp.far,
                        _ => return Err(invalid),
                    };
                } else {
                    let v = self.cpu.r[rd];
                    match reg {
                        0x100 => cp.c1 = 0x7a | v & 0x3305,
                        0x200 => cp.ttbr = v & !16383,
                        0x300 => cp.domains = v,
                        0x500 => cp.dfsr = v % 256,
                        0x501 => cp.ifsr = v % 256,
                        0x600 => cp.far = v,
                        0x704
                        | 0x760..=0x762
                        | 0x7a0..=0x7a2
                        | 0x7e0..=0x7e2
                        | 0x750
                        | 0x751
                        | 0x770
                        | 0x7a4
                        | 0x850
                        | 0x851
                        | 0x860
                        | 0x861
                        | 0x870
                        | 0x871 => {}
                        _ => return Err(invalid),
                    }
                }
            }
            _ => return self.instruction(word, perms),
        }
        self.pc = self.pc.wrapping_add(4);
        Ok(())
    }
}
