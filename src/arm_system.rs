//! ARM926EJ-S supervisor profile shared by the JIT host and no_std runtime.
//! The active bank is always in State, including while bound to x64 registers.
use crate::abi::*;
pub mod board;
pub mod mmu;
pub mod shadow;

pub const TARGET_FAULT: u32 = 4;
pub const INSTRUCTION_FAULT: u32 = 5;
pub const FETCH_FAULT: u32 = 6;
pub const BOARD_IRQ: u32 = 7;
// Low byte is the width. These accesses must bypass both mapping caches.
pub const USER_ACCESS: u32 = 1 << 8;
pub const SWAP_ACCESS: u32 = 1 << 9;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
#[cfg_attr(misa_host, derive(serde::Serialize, serde::Deserialize))]
pub struct State {
    pub r: [u32; 15],
    pub n: u8,
    pub z: u8,
    pub c: u8,
    pub v: u8,
    pub q: u8,
}

pub const USR: u32 = 0x10;
pub const FIQ: u32 = 0x11;
pub const IRQ: u32 = 0x12;
pub const SVC: u32 = 0x13;
pub const ABT: u32 = 0x17;
pub const UND: u32 = 0x1b;
pub const SYS: u32 = 0x1f;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
#[cfg_attr(misa_host, derive(serde::Serialize, serde::Deserialize))]
pub struct System {
    // T lives in the dispatch key and NZCVQ in State. Keep only I:F:mode here.
    pub control: u32,
    pub sp_lr: [[u32; 2]; 6],
    pub high: [u32; 5],
    pub saved: [u32; 6],
    pub cp: Cp15,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
#[cfg_attr(misa_host, derive(serde::Serialize, serde::Deserialize))]
pub struct Cp15 {
    pub c1: u32,
    pub ttbr: u32,
    pub domains: u32,
    pub dfsr: u32,
    pub ifsr: u32,
    pub far: u32,
}

#[repr(C)]
pub struct Context {
    pub exec: Execution,
    pub cpu: State,
    pub scratch: u32,   // temporary for a multi-register load with overlapping base
    pub adjusted: u32,  // indexed writeback commits only after the access succeeds
    pub address: u32,   // original address of a doubleword transfer
    pub return_pc: u32, // LDM^ loads the PC before restoring the CPSR
    pub sys: System,
    pub fetch_pa: u32,
    pub suffix_pa: u32,
    pub suffix_fsr: u32,
    pub board: board::Board,
    pub reuse: ReuseCounts,
    pub retained: ReuseCounts,
    pub has_retained: u32,
    pub paging: shadow::Policy,
    pub mapping: shadow::Stats,
}

const _: () = {
    assert!(size_of::<Context>() <= PAGE);
    assert!(core::mem::offset_of!(Context, cpu) == size_of::<Execution>());
    assert!(core::mem::offset_of!(Context, scratch) == size_of::<Execution>() + size_of::<State>());
};

fn bank(mode: u32) -> Option<usize> {
    match mode {
        USR | SYS => Some(0),
        FIQ => Some(1),
        IRQ => Some(2),
        SVC => Some(3),
        ABT => Some(4),
        UND => Some(5),
        _ => None,
    }
}

impl System {
    pub fn initial() -> Self {
        Self {
            control: SVC | 0xc0,
            // Alignment checking is fixed on. c1[6:3] read as ones.
            cp: Cp15 {
                c1: 0x7a,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    pub fn mode(&self) -> u32 {
        self.control & 31
    }

    fn switch(&mut self, cpu: &mut State, control: u32) {
        let from = bank(self.mode()).unwrap_or(0);
        let to = bank(control & 31).unwrap_or(0);
        if from != to {
            if from == 1 || to == 1 {
                self.high.swap_with_slice(&mut cpu.r[8..13]);
            }
            self.sp_lr[from].copy_from_slice(&cpu.r[13..]);
            cpu.r[13..].copy_from_slice(&core::mem::take(&mut self.sp_lr[to]));
        }
        self.control = control & 0xdf;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Continue,
    Switch,
    Flush,
    Code,
    Result,
}

// These ARM-state instructions need the synchronized register file. Decode
// the operand restrictions in the runtime, after the predicate has passed.
pub fn system_instruction(w: u32) -> bool {
    w & 0x0fbf_0fff == 0x010f_0000 // MRS
        || w & 0x0fb0_fff0 == 0x0120_f000 // MSR register
        || w & 0x0fb0_f000 == 0x0320_f000 // MSR immediate
        || w & 0x0f00_0f10 == 0x0e00_0f10 // MRC/MCR p15
        || w == 0x01b0_f00e // MOVS pc,lr
        || w & 0x0fff_f000 == 0x025e_f000 // SUBS pc,lr,#imm
        || w >> 24 == 15 // SVC
}

impl Context {
    pub fn status(&self) -> u32 {
        let s = &self.cpu;
        self.sys.control
            | ((self.exec.key as u32 & 1) << 5)
            | (u32::from(s.n) << 31)
            | (u32::from(s.z) << 30)
            | (u32::from(s.c) << 29)
            | (u32::from(s.v) << 28)
            | (u32::from(s.q) << 27)
    }

    fn flags(&mut self, value: u32) {
        self.cpu.n = (value >> 31) as u8;
        self.cpu.z = (value >> 30 & 1) as u8;
        self.cpu.c = (value >> 29 & 1) as u8;
        self.cpu.v = (value >> 28 & 1) as u8;
        self.cpu.q = (value >> 27 & 1) as u8;
    }

    fn enter(&mut self, mode: u32, vector: u32, lr: u32) -> Effect {
        self.sys.saved[bank(mode).unwrap_or(0)] = self.status();
        self.sys
            .switch(&mut self.cpu, mode | 0x80 | (self.sys.control & 0x40));
        self.cpu.r[14] = lr;
        let base = if self.sys.cp.c1 & (1 << 13) == 0 {
            0
        } else {
            0xffff_0000
        };
        self.exec.key = u64::from(base | vector);
        Effect::Switch
    }

    fn next(&self) -> u32 {
        let key = self.exec.key as u32;
        (key & !1).wrapping_add(if key & 1 != 0 { 2 } else { 4 })
    }

    pub fn trap(&mut self) -> Option<Effect> {
        let pc = self.exec.key as u32 & !1;
        Some(match self.exec.fault_kind {
            BOARD_IRQ => {
                self.board.irq(pc);
                self.enter(IRQ, 0x18, pc.wrapping_add(4))
            }
            ALIGN_FAULT | READ_FAULT | WRITE_FAULT => {
                self.board.data_aborts += 1;
                if self.exec.fault_kind == ALIGN_FAULT {
                    self.sys.cp.dfsr = 1;
                }
                self.sys.cp.far = self.exec.fault_va;
                self.enter(ABT, 16, pc.wrapping_add(8))
            }
            FETCH_FAULT => {
                self.board.prefetch_aborts += 1;
                self.enter(ABT, 12, pc.wrapping_add(4))
            }
            INSTRUCTION_FAULT | TARGET_FAULT => self.enter(UND, 4, self.next()),
            _ => return None,
        })
    }

    pub fn instruction(&mut self, w: u32) -> Effect {
        let next = self.next();
        let thumb = self.exec.key & 1 != 0;
        if thumb || w >> 24 == 15 {
            let imm = w & if thumb { 255 } else { 0xff_ffff };
            if self.board.ram_bytes == 0
                && self.sys.mode() == SVC
                && imm == 0
                && self.cpu.r[7] == RESULT_CALL
            {
                return Effect::Result;
            }
            return self.enter(SVC, 8, next);
        }
        // All remaining helpers are ARM-state operations. Exception
        // returns replace this fall-through key with the restored PC/T.
        self.exec.key = u64::from(next);
        self.privileged(w).unwrap_or_else(|| {
            if self.board.ram_bytes != 0 {
                self.board.fault(next.wrapping_sub(4), INSTRUCTION_FAULT, w);
            }
            self.enter(UND, 4, next)
        })
    }

    fn privileged(&mut self, w: u32) -> Option<Effect> {
        let rd = (w >> 12 & 15) as usize;
        let mode = self.sys.mode();
        let index = bank(mode)?;
        let saved = w & (1 << 22) != 0;
        let imm = (w & 255).rotate_right((w >> 7) & 30);
        if w >> 24 == 14 {
            return self.cp15(w, rd);
        }
        let ldm_return = w & 0x0e50_8000 == 0x0850_8000;
        if ldm_return || w == 0x01b0_f00e || w & 0x0fff_f000 == 0x025e_f000 {
            if index == 0 {
                return None;
            }
            let status = self.sys.saved[index];
            bank(status & 31)?;
            let target = if ldm_return {
                self.return_pc
            } else {
                self.cpu.r[14].wrapping_sub(if w == 0x01b0_f00e { 0 } else { imm })
            };
            self.flags(status);
            self.sys.switch(&mut self.cpu, status);
            self.exec.key = u64::from(if status & 32 != 0 {
                target | 1
            } else {
                target & !3
            });
            return Some(Effect::Switch);
        }
        if saved && index == 0 {
            return None;
        }
        if w & (1 << 21) == 0 {
            // MRS
            if rd == 15 {
                return None;
            }
            self.cpu.r[rd] = if saved {
                self.sys.saved[index]
            } else {
                self.status()
            };
            return Some(Effect::Continue);
        }
        let value = if w & (1 << 25) != 0 {
            imm
        } else {
            *self.cpu.r.get((w & 15) as usize)?
        };
        let mask = (if w & (1 << 19) != 0 { 0xf800_0000 } else { 0 })
            | (if w & (1 << 16) != 0 && mode != USR {
                0xff
            } else {
                0
            });
        let mut effect = Effect::Continue;
        if saved {
            let old = self.sys.saved[index];
            self.sys.saved[index] = (old & !mask) | (value & mask);
        } else {
            if mask & 255 != 0 {
                bank(value & 31)?;
                if value & 32 != 0 {
                    return None;
                }
                if value & 31 != mode {
                    effect = Effect::Switch;
                }
                self.sys.switch(&mut self.cpu, value);
            }
            if mask >> 31 != 0 {
                self.flags(value);
            }
        }
        Some(effect)
    }

    fn cp15(&mut self, w: u32, rd: usize) -> Option<Effect> {
        if self.sys.mode() == USR || w >> 21 & 7 != 0 {
            return None;
        }
        let read = w & (1 << 20) != 0;
        let op = (w >> 16 & 15, w & 15, w >> 5 & 7);
        if rd == 15 {
            // ARM926 test/clean loops terminate immediately on coherent RAM.
            if read && matches!(op, (7, 10 | 14, 3)) {
                self.flags(1 << 30 | (u32::from(self.cpu.q) << 27));
                return Some(Effect::Continue);
            }
            return None;
        }
        let value = self.cpu.r[rd];
        let cp = &mut self.sys.cp;
        let (reg, mask) = match op {
            (0, 0, 0) if read => {
                self.cpu.r[rd] = 0x4106_9265;
                return Some(Effect::Continue);
            }
            (0, 0, 1) if read => {
                self.cpu.r[rd] = 0x01dd_20d2; // ARM926 cache type
                return Some(Effect::Continue);
            }
            (1, 0, 0) => (&mut cp.c1, 0x3305),
            (2, 0, 0) => (&mut cp.ttbr, 0xffff_c000),
            (3, 0, 0) => (&mut cp.domains, u32::MAX),
            (5, 0, 0) => (&mut cp.dfsr, 255),
            (5, 0, 1) => (&mut cp.ifsr, 255),
            (6, 0, 0) => (&mut cp.far, u32::MAX),
            (7, 0, 4) if !read => {
                if self.board.ram_bytes != 0 {
                    self.board.wait();
                }
                return Some(Effect::Continue);
            }
            (7, 5, 0 | 1) | (7, 7, 0) if !read => return Some(Effect::Code),
            (7, 6 | 10 | 14, 0..=2) if !read => return Some(Effect::Continue),
            (7, 10, 4) if !read => return Some(Effect::Continue), // drain write buffer
            (8, 5..=7, 0 | 1) if !read => return Some(Effect::Flush),
            _ => return None,
        };
        if read {
            self.cpu.r[rd] = *reg;
        } else {
            *reg = (*reg & !mask) | (value & mask);
            if op.0 == 2 {
                return Some(Effect::Switch);
            }
            if op.0 <= 3 {
                return Some(Effect::Flush);
            }
        }
        Some(Effect::Continue)
    }
}
