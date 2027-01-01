//! Test oracle. Decode one instruction at a time and follow the image's
//! physical tables independently of the production decoder and walker.
use super::{Image, SP, Stop};
use Stop::{Result as Done, Trap};

mod compressed;
mod float;
mod supervisor;

pub(super) struct Reference {
    rvc: bool,
    supervisor: bool,
    pub sys: crate::sv39::System,
    pub x: [u64; 32],
    pub f: [u64; 32],
    pub fcsr: u32,
    pub pc: u64,
    pub ram: Vec<u64>,
    pub word: Option<u32>,
    pub mmio: Option<(u64, usize, bool)>,
    pub reservation: Option<(usize, usize)>, // byte address and size
}

fn extend(v: u64, bits: u32) -> u64 {
    ((v << (64 - bits)) as i64 >> (64 - bits)) as u64
}

fn multiply_divide(a: u64, b: u64, f: u32) -> u64 {
    let (s, t) = (a as i64, b as i64);
    match f {
        0 => a.wrapping_mul(b),
        1 => ((s as i128 * t as i128) >> 64) as u64,
        2 => ((s as i128 * b as i128) >> 64) as u64,
        3 => ((a as u128 * b as u128) >> 64) as u64,
        4 if b != 0 => s.wrapping_div(t) as u64,
        5 if b != 0 => a / b,
        4 | 5 => u64::MAX,
        6 if b != 0 => s.wrapping_rem(t) as u64,
        7 if b != 0 => a % b,
        6 | 7 => a,
        _ => unreachable!(),
    }
}

impl Reference {
    pub fn sbi(boot: &super::board::Boot) -> Self {
        let mut ram = vec![0; boot.sys.config.bytes as usize / 8];
        boot.install(object::pod::bytes_of_slice_mut(&mut ram));
        Self {
            rvc: boot.rvc,
            supervisor: true,
            sys: boot.sys,
            x: boot.x,
            f: [0; 32],
            fcsr: 0,
            pc: boot.entry,
            ram,
            word: None,
            mmio: None,
            reservation: None,
        }
    }

    pub fn new(image: &Image) -> Self {
        let mut x = [0; 32];
        let mut sys = crate::sv39::System::default();
        if !image.supervisor {
            x[2] = SP;
            sys.satp = 8 << 60;
            sys.sstatus = 0x6000;
        }
        Self {
            rvc: image.rvc,
            supervisor: image.supervisor,
            sys,
            x,
            f: [0; 32],
            fcsr: 0,
            pc: image.entry,
            ram: image.ram.clone(),
            word: None,
            mmio: None,
            reservation: None,
        }
    }

    fn physical(&mut self, va: u64, width: usize, permission: u64) -> Result<usize, Stop> {
        self.resolve(va, width, permission, false)
    }

    // Report the bus transaction before committing its register or PC.
    // The test supplies the device response separately from the JIT.
    fn resolve(
        &mut self,
        va: u64,
        width: usize,
        permission: u64,
        devices: bool,
    ) -> Result<usize, Stop> {
        let kind = match permission {
            8 => 0,
            2 => 4,
            4 => 6,
            _ => unreachable!(),
        };
        if va & (width as u64 - 1) != 0 {
            return Err(Trap(kind, va));
        }
        let denied = Trap(if permission == 8 { 12 } else { kind + 9 }, va);
        let fault = Trap(kind + 1, va);
        let capacity = self.ram.len() as u64 * 8;
        let base = self.sys.config.base;
        let mut target = |pa| {
            if (base..base + capacity).contains(&pa) {
                Ok((pa - base) as usize)
            } else if devices
                && self.sys.config.sbi == 1
                && (matches!(
                    (pa, width),
                    (0x1000_0000..=0x1000_0007, 1) | (0xc00_0000..=0xc3f_ffff, 4)
                ) || (self.sys.config.disk != 0
                    && width == 4
                    && (0x1000_1000..0x1000_2000).contains(&pa)))
            {
                self.mmio = Some((pa, width, permission == 4));
                Err(Stop::Mmio)
            } else {
                Err(fault)
            }
        };
        if self.sys.satp >> 60 == 0 {
            return target(va);
        }
        if (1 << 38..0xffff_ffc0_0000_0000).contains(&va) {
            return Err(denied);
        }
        let mut ppn = self.sys.satp & 0xfff_ffff_ffff;
        for level in (0..3).rev() {
            let vpn = va >> (12 + 9 * level) & 0x1ff;
            let slot = (ppn * 512 + vpn).checked_sub(base / 8).ok_or(fault)?;
            let pte = self.ram.get_mut(slot as usize).ok_or(fault)?;
            let flags = *pte & 0xff;
            if *pte >= 1 << 54 || flags & 1 == 0 || flags & 6 == 4 {
                return Err(denied);
            }
            ppn = *pte >> 10;
            if flags & 0xe == 0 {
                if flags & 0xd0 != 0 {
                    return Err(denied);
                }
            } else {
                let user_page = flags & 16 != 0;
                if self.sys.user == 1 && !user_page
                    || self.sys.user == 0
                        && user_page
                        && (permission == 8 || self.sys.sstatus & 0x40000 == 0)
                {
                    return Err(denied);
                }
                let read_exec =
                    permission == 2 && flags & 8 != 0 && self.sys.sstatus & 0x80000 != 0;
                let span = 4096 * 512u64.pow(level);
                if (flags & permission == 0 && !read_exec) || !(ppn * 4096).is_multiple_of(span) {
                    return Err(denied);
                }
                let pa = ppn * 4096 + va % span;
                let result = target(pa);
                if result != Err(fault) {
                    *pte |= if permission == 4 { 0xc0 } else { 0x40 };
                }
                return result;
            }
        }
        Err(denied)
    }

    fn read(&mut self, va: u64, width: usize, permission: u64) -> Result<u64, Stop> {
        let at = self.physical(va, width, permission)?;
        Ok(self.read_at(at, width))
    }

    fn read_at(&self, at: usize, width: usize) -> u64 {
        let mut bytes = [0; 8];
        bytes[..width].copy_from_slice(&object::pod::bytes_of_slice(&self.ram)[at..at + width]);
        u64::from_le_bytes(bytes)
    }

    fn atomic(&mut self, w: u64, va: u64, b: u64, width: usize) -> Result<u64, Stop> {
        let op = w >> 27;
        let bits = width as u32 * 8;
        if op == 2 && w & 0x01f0_0000 == 0 {
            let pa = self.physical(va, width, 2)?;
            self.reservation = Some((pa, width));
            return Ok(extend(self.read_at(pa, width), bits));
        }
        // Sign extension preserves the unsigned ordering of the two
        // operands as well. Only the low 'width' bytes are written back.
        let update: fn(u64, u64) -> u64 = match op {
            0 => u64::wrapping_add,
            1 | 3 => |_, b| b,
            4 => |a, b| a ^ b,
            8 => |a, b| a | b,
            12 => |a, b| a & b,
            16 => |a, b| if (a as i64) < (b as i64) { a } else { b },
            20 => |a, b| if (a as i64) > (b as i64) { a } else { b },
            24 => u64::min,
            28 => u64::max,
            _ => return Err(Trap(2, w)),
        };
        let pa = self.physical(va, width, 4)?;
        let previous = self.reservation.take();
        if op == 3 && previous != Some((pa, width)) {
            return Ok(1);
        }
        let a = extend(self.read_at(pa, width), bits);
        let new = update(a, extend(b, bits));
        object::pod::bytes_of_slice_mut(&mut self.ram)[pa..pa + width]
            .copy_from_slice(&new.to_le_bytes()[..width]);
        Ok(if op == 3 { 0 } else { a })
    }

    pub fn step(&mut self) -> Result<(), Stop> {
        // For single-instruction blocks the clock ticks just before execution.
        // Deliver pending interrupts before charging the handler's first step.
        if self.sys.config.sbi != 0 {
            let s = &self.sys;
            let mut pending = s.pending;
            if s.deadline != u64::MAX && s.time >= s.deadline {
                pending |= 32;
            }
            if let Some(irq) = [9, 1, 5]
                .into_iter()
                .find(|&n| pending & s.sie & (1 << n) != 0)
                && (s.user != 0 || s.sstatus & 2 != 0)
            {
                self.reservation = None;
                match irq {
                    9 => self.sys.external_interrupts += 1,
                    1 => self.sys.software_interrupts += 1,
                    _ => self.sys.timer_interrupts += 1,
                }
                let cause = 0x8000_0000_0000_0000 | irq as u64;
                if !self.take_trap(cause, 0) {
                    return Err(Trap(cause, 0));
                }
            }
            self.sys.time = self.sys.time.wrapping_add(1);
        }
        let result = self.execute();
        if let Err(Trap(cause, value)) = result {
            self.reservation = None;
            if self.supervisor && self.take_trap(cause, value) {
                return Ok(());
            }
        }
        result
    }

    fn execute(&mut self) -> Result<(), Stop> {
        self.word = None;
        self.mmio = None;
        let pc = self.pc;
        let w = if self.rvc {
            let low = self.read(pc, 2, 8)?;
            if low & 3 != 3 {
                self.word = Some(low as u32);
                return self.compressed(low);
            }
            low | self.read(pc.wrapping_add(2), 2, 8)? << 16
        } else {
            self.read(pc, 4, 8)?
        };
        self.word = Some(w as u32);
        self.standard(w, pc.wrapping_add(4))
    }

    pub(super) fn standard(&mut self, w: u64, fallthrough: u64) -> Result<(), Stop> {
        let pc = self.pc;
        let illegal = Trap(2, w);
        let rd = ((w >> 7) & 31) as usize;
        let a = self.x[(w >> 15 & 31) as usize];
        let b = self.x[(w >> 20 & 31) as usize];
        let f = (w >> 12 & 7) as u32;
        let top = w >> 25;
        let imm = extend(w >> 20, 12);
        let mut next = fallthrough;
        let op = w & 127;
        if self.sys.sstatus & 0x6000 == 0
            && (matches!(op, 7 | 0x27 | 0x43 | 0x47 | 0x4b | 0x4f | 0x53)
                || (op == 0x73 && f != 0 && matches!(w >> 20, 1..=3)))
        {
            return Err(illegal);
        }
        let value = match op {
            0x37 => Some(extend(w & !4095, 32)),
            0x17 => Some(pc.wrapping_add(extend(w & !4095, 32))),
            0x6f => {
                let offset =
                    (w >> 31 << 20) | (w & 0xff000) | ((w >> 20 & 1) << 11) | (w >> 20 & 0x7fe);
                next = pc.wrapping_add(extend(offset, 21));
                Some(fallthrough)
            }
            0x67 if f == 0 => {
                next = a.wrapping_add(imm) & !1;
                Some(fallthrough)
            }
            0x63 => {
                let take = match f {
                    0 => a == b,
                    1 => a != b,
                    4 => (a as i64) < b as i64,
                    5 => (a as i64) >= b as i64,
                    6 => a < b,
                    7 => a >= b,
                    _ => return Err(illegal),
                };
                if take {
                    let offset = (w >> 31 << 12)
                        | ((w >> 7 & 1) << 11)
                        | ((w >> 25 & 63) << 5)
                        | (w >> 7 & 30);
                    next = pc.wrapping_add(extend(offset, 13));
                }
                None
            }
            0x03 if f < 7 => {
                let width = 1 << (f % 4);
                let at = self.resolve(a.wrapping_add(imm), width, 2, true)?;
                let n = self.read_at(at, width);
                Some(if f < 4 {
                    extend(n, width as u32 * 8)
                } else {
                    n
                })
            }
            0x07 if matches!(f, 2 | 3) => {
                let raw = self.read(a.wrapping_add(imm), 1 << f, 2)?;
                self.sys.sstatus |= 0x6000;
                self.f[rd] = if f == 2 {
                    raw | 0xffff_ffff_0000_0000
                } else {
                    raw
                };
                None
            }
            0x23 | 0x27 if f < 4 && (op == 0x23 || f >= 2) => {
                let width = 1 << f;
                let offset = extend(top * 32 + rd as u64, 12);
                let at = self.resolve(a.wrapping_add(offset), width, 4, op == 0x23)?;
                let b = if op == 0x27 {
                    self.f[(w >> 20 & 31) as usize]
                } else {
                    b
                };
                object::pod::bytes_of_slice_mut(&mut self.ram)[at..at + width]
                    .copy_from_slice(&b.to_le_bytes()[..width]);
                self.reservation = None;
                None
            }
            0x2f if f == 2 || f == 3 => Some(self.atomic(w, a, b, 1 << f)?),
            0x13 => Some(match f {
                0 => a.wrapping_add(imm),
                1 if w >> 26 == 0 => a << (imm & 63),
                2 => u64::from((a as i64) < imm as i64),
                3 => u64::from(a < imm),
                4 => a ^ imm,
                5 if w >> 26 == 0 => a >> (imm & 63),
                5 if w >> 26 == 16 => ((a as i64) >> (imm & 63)) as u64,
                6 => a | imm,
                7 => a & imm,
                _ => return Err(illegal),
            }),
            0x33 => Some(match (top, f) {
                (1, _) => multiply_divide(a, b, f),
                (0, 0) => a.wrapping_add(b),
                (32, 0) => a.wrapping_sub(b),
                (0, 1) => a << (b & 63),
                (0, 2) => u64::from((a as i64) < b as i64),
                (0, 3) => u64::from(a < b),
                (0, 4) => a ^ b,
                (0, 5) => a >> (b & 63),
                (32, 5) => ((a as i64) >> (b & 63)) as u64,
                (0, 6) => a | b,
                (0, 7) => a & b,
                _ => return Err(illegal),
            }),
            0x1b | 0x3b => {
                let low = a as u32;
                let rhs = if op == 0x1b { imm as u32 } else { b as u32 };
                let value = match (op, top, f) {
                    (0x1b, _, 0) | (0x3b, 0, 0) => low.wrapping_add(rhs),
                    (0x3b, 32, 0) => low.wrapping_sub(rhs),
                    (_, 0, 1) => low.wrapping_shl(rhs),
                    (_, 0, 5) => low.wrapping_shr(rhs),
                    (_, 32, 5) => (low as i32).wrapping_shr(rhs) as u32,
                    (0x3b, 1, 0) => low.wrapping_mul(rhs),
                    (0x3b, 1, 4 | 6) => multiply_divide(extend(a, 32), extend(b, 32), f) as u32,
                    (0x3b, 1, 5 | 7) => multiply_divide(low.into(), rhs.into(), f) as u32,
                    _ => return Err(illegal),
                };
                Some(value as i32 as u64)
            }
            0x0f if f <= 1 => None, // every step already fetches from RAM
            0x73 if w == 0x73 && self.sys.user != 0 => return Err(Trap(8, 0)),
            0x73 if w == 0x73 && self.sys.config.sbi != 0 => {
                self.pc = fallthrough;
                self.reservation = None;
                return Err(Stop::Sbi);
            }
            0x73 if w == 0x73 && self.x[17] == 0x4d49_5341 => return Err(Done(self.x[10])),
            0x73 if w == 0x73 => return Err(Trap(9, 0)),
            0x73 if w == 0x0010_0073 => return Err(Trap(3, pc)),
            0x73 if self.supervisor && !matches!(w >> 20, 1..=3) => return self.privileged(w),
            0x73 => {
                let (mask, shift) = match w >> 20 {
                    1 => (0x1f, 0),
                    2 => (0xe0, 5),
                    3 => (0xff, 0),
                    _ => return Err(illegal),
                };
                let old = self.fcsr & mask;
                let source = if f & 4 == 0 { a } else { w >> 15 & 31 };
                let bits = (source as u32) << shift & mask;
                self.fcsr = match f & 3 {
                    1 => (self.fcsr & !mask) | bits,
                    2 => self.fcsr | bits,
                    3 => self.fcsr & !bits,
                    _ => return Err(illegal),
                };
                if f & 3 == 1 || (w >> 15) & 31 != 0 {
                    self.sys.sstatus |= 0x6000;
                }
                Some(u64::from(old >> shift))
            }
            0x43 | 0x47 | 0x4b | 0x4f | 0x53 => {
                let flags = self.fcsr;
                let result = self.floating(w)?;
                if result.is_none() || flags != self.fcsr {
                    self.sys.sstatus |= 0x6000;
                }
                result
            }
            _ => return Err(illegal),
        };
        if !self.rvc && next & 3 != 0 {
            return Err(Trap(0, next));
        }
        if let Some(n) = value
            && rd != 0
        {
            self.x[rd] = n;
        }
        self.pc = next;
        Ok(())
    }
}
