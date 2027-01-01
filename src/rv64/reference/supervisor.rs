//! Test-only S/U transitions. Decode CSRs separately from the VP and use
//! the observed state, without any cache or invalidation machinery.
use super::{Reference, Stop, Trap};

impl Reference {
    pub(super) fn take_trap(&mut self, cause: u64, value: u64) -> bool {
        let s = &mut self.sys;
        s.sepc = self.pc;
        s.scause = cause;
        s.stval = value;
        if s.vector_set == 0 {
            return false;
        }
        let saved = ((s.sstatus & 2) << 4) | (u64::from(s.user == 0) << 8);
        s.sstatus = (s.sstatus & !0x122) | saved;
        s.user = 0;
        self.pc = s.stvec;
        true
    }

    pub(super) fn privileged(&mut self, w: u64) -> Result<(), Stop> {
        let illegal = Trap(2, w);
        let s = &mut self.sys;
        let rd = (w >> 7 & 31) as usize;
        let op = w >> 12 & 7;
        let src = w >> 15 & 31;
        let addr = w >> 20;
        let board = s.config.sbi == 1;
        if s.user == 1 && !(board && addr == 0xc01 && s.scounteren & 2 != 0) {
            return Err(illegal);
        }
        if op == 0 {
            if board && w == 0x1050_0073 {
                if s.sie & s.pending == 0 && s.sie & 32 != 0 && s.deadline < u64::MAX {
                    let elapsed = s.deadline.saturating_sub(s.time);
                    s.time += elapsed;
                    s.idle_ticks = s.idle_ticks.wrapping_add(elapsed);
                }
                self.pc = self.pc.wrapping_add(4);
            } else if w == 0x1020_0073 {
                s.user = u32::from(s.sstatus & 256 == 0);
                let ie = (s.sstatus >> 4) & 2;
                s.sstatus = (s.sstatus & !0x102) | 0x20 | ie;
                self.reservation = None;
                self.pc = s.sepc;
            } else if w >> 25 == 9 && rd == 0 {
                self.pc = self.pc.wrapping_add(4);
            } else {
                return Err(illegal);
            }
            return Ok(());
        }
        let old = match addr {
            0x104 if board => s.sie,
            0x106 if board => s.scounteren,
            0x144 if board => {
                s.pending | u64::from(s.deadline != u64::MAX && s.time >= s.deadline) << 5
            }
            0xc00 | 0xc01 if board => s.time,
            0x100 => s.sstatus | 0x2_0000_0000 | (u64::from(s.sstatus >> 13 & 3 == 3) << 63),
            0x105 => s.stvec,
            0x140 => s.sscratch,
            0x141 => s.sepc,
            0x142 => s.scause,
            0x143 => s.stval,
            0x180 => s.satp,
            _ => return Err(illegal),
        };
        let operand = if op >= 5 { src } else { self.x[src as usize] };
        let write = match op {
            1 | 5 => Some(operand),
            2 | 6 => (src != 0).then_some(old | operand),
            3 | 7 => (src != 0).then_some(old & !operand),
            _ => return Err(illegal),
        };
        if let Some(value) = write {
            match addr {
                0x104 => s.sie = value & 0x222,
                0x106 => s.scounteren = value & 2,
                0x144 => s.pending = (s.pending & !2) | (value & 2),
                0xc00 | 0xc01 => return Err(illegal),
                0x100 => s.sstatus = value & 0xc6122,
                0x105 => {
                    s.stvec = value & !3;
                    s.vector_set = 1;
                }
                0x140 => s.sscratch = value,
                0x141 => s.sepc = value & if self.rvc { !1 } else { !3 },
                0x142 => s.scause = value,
                0x143 => s.stval = value,
                0x180 => {
                    if let Some(new) = match value >> 60 {
                        0 => Some(0),
                        8 => Some(value & 0x8000_0fff_ffff_ffff),
                        _ => None,
                    } {
                        s.satp = new;
                        self.reservation = None;
                    }
                }
                _ => unreachable!(),
            }
        }
        if rd != 0 {
            self.x[rd] = old;
        }
        self.pc = self.pc.wrapping_add(4);
        Ok(())
    }
}
