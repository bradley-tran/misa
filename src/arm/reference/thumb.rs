//! Scalar execution for mixed-state ELF tests. Keep the decoder separate
//! from translation so that comparisons cover instruction selection too.
use super::*;

impl Expected {
    fn nz(&mut self, value: u32) {
        self.cpu.n = (value >> 31) as u8;
        self.cpu.z = u8::from(value == 0);
    }

    fn sum(&mut self, a: u32, b: u32, subtract: bool) -> u32 {
        let (result, carry, overflow) = if subtract {
            let (value, borrow) = a.overflowing_sub(b);
            (value, !borrow, (a as i32).overflowing_sub(b as i32).1)
        } else {
            let (value, carry) = a.overflowing_add(b);
            (value, carry, (a as i32).overflowing_add(b as i32).1)
        };
        self.nz(result);
        self.cpu.c = carry.into();
        self.cpu.v = overflow.into();
        result
    }

    pub(super) fn thumb_instruction(
        &mut self,
        h: u16,
        perms: &[u8; FLAT_PAGES],
    ) -> Result<(), Stop> {
        self.instructions += 1;
        let invalid = Stop::Instruction(h.into());
        let pc = self.pc;
        let mut next = pc.wrapping_add(2);
        let rd = (h & 7) as usize;
        let rn = (h >> 3 & 7) as usize;
        let x = (h >> 6 & 7) as usize;
        let dest = (h >> 8 & 7) as usize;
        let imm = u32::from(h & 255);
        let r = self.cpu.r;
        match h >> 11 {
            0 if h < 64 => {
                self.cpu.r[rd] = r[rn];
                self.nz(r[rn]);
            }
            3 => {
                let rhs = if h & 1024 == 0 { r[x] } else { x as u32 };
                self.cpu.r[rd] = self.sum(r[rn], rhs, h & 512 != 0);
            }
            4 => {
                self.cpu.r[dest] = imm;
                self.nz(imm);
            }
            5 => {
                self.sum(r[dest], imm, true);
            }
            6 | 7 => self.cpu.r[dest] = self.sum(r[dest], imm, h >> 11 == 7),
            8 if h & 0xffc0 == 0x4280 => {
                self.sum(r[rd], r[rn], true);
            }
            8 if dest == 7 && rd == 0 => {
                let rm = (h >> 3 & 15) as usize;
                if rm == 15 {
                    return Err(invalid);
                }
                next = self.exchange(r[rm])?;
                if h & 128 != 0 {
                    self.cpu.r[14] = pc.wrapping_add(2) | 1;
                }
            }
            8 if (4..=6).contains(&dest) => {
                let left = if h & 128 == 0 { rd } else { rd + 8 };
                let right = if h & 64 == 0 { rn } else { rn + 8 };
                if (left < 8 && right < 8) || left == 15 || right == 15 {
                    return Err(invalid);
                }
                match dest {
                    4 => self.cpu.r[left] = r[left].wrapping_add(r[right]),
                    5 => {
                        self.sum(r[left], r[right], true);
                    }
                    _ => self.cpu.r[left] = r[right],
                }
            }
            9 => self.access(
                perms,
                (pc.wrapping_add(4) & !3).wrapping_add(imm * 4),
                true,
                false,
                dest,
            )?,
            10 | 11 => {
                let (load, byte) = match h >> 9 & 7 {
                    0 => (false, false),
                    2 => (false, true),
                    4 => (true, false),
                    6 => (true, true),
                    _ => return Err(invalid),
                };
                self.access(perms, r[rn].wrapping_add(r[x]), load, byte, rd)?;
            }
            12..=15 => {
                let byte = h >> 11 >= 14;
                let offset = u32::from(h >> 6 & 31) << if byte { 0 } else { 2 };
                self.access(perms, r[rn].wrapping_add(offset), h & 0x800 != 0, byte, rd)?;
            }
            18 | 19 => self.access(
                perms,
                r[13].wrapping_add(imm * 4),
                h >> 11 == 19,
                false,
                dest,
            )?,
            21 => self.cpu.r[dest] = r[13].wrapping_add(imm * 4),
            22 if dest == 0 => {
                self.cpu.r[13] = if imm < 128 {
                    r[13].wrapping_add(imm * 4)
                } else {
                    r[13].wrapping_sub((imm - 128) * 4)
                };
            }
            22 | 23 if matches!(dest, 4 | 5) => self.multiple(h.into(), perms, &mut next)?,
            24 | 25 => self.multiple(h.into(), perms, &mut next)?,
            26 | 27 => match h >> 8 & 15 {
                15 => return Err(self.svc(imm)),
                14 => return Err(invalid),
                cond if passes(&self.cpu, cond.into()) => {
                    let delta = (imm as i32 ^ 128) - 128;
                    next = pc.wrapping_add(4).wrapping_add_signed(delta * 2);
                }
                _ => {}
            },
            28 => {
                let delta = i32::from((h & 2047) ^ 1024) - 1024;
                next = pc.wrapping_add(4).wrapping_add_signed(delta * 2);
            }
            30 => {
                let index = if self.system.is_some() {
                    self.supervisor_fetch(next)?
                } else {
                    let index = next as usize;
                    if index >= self.ram.len() || perms[index / PAGE] & FLAT_X == 0 {
                        return Err(Stop::Fetch);
                    }
                    index
                };
                let second = u16::from_le_bytes(self.ram[index..index + 2].try_into().unwrap());
                let delta =
                    (i32::from((h & 2047) ^ 1024) - 1024) * 4096 + i32::from(second & 2047) * 2;
                next = pc.wrapping_add(4).wrapping_add_signed(delta);
                match second >> 11 {
                    31 => {}
                    29 if second & 1 == 0 => {
                        self.thumb = false;
                        next &= !3;
                    }
                    _ => return Err(Stop::Instruction(u32::from(h) << 16 | u32::from(second))),
                }
                self.cpu.r[14] = pc.wrapping_add(4) | 1;
            }
            _ => return Err(invalid),
        }
        self.pc = next;
        Ok(())
    }
}
