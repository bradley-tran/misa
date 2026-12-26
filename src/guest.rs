//! RV32 operations that run in the partition outside the generated fast paths.
//! No host calls. Each operation reports what has to be invalidated before dispatch.
use crate::{
    abi::*,
    sv32::{self, Access},
};

type Fault = (u32, u32);

#[derive(PartialEq, Debug)]
pub enum Effect {
    None,
    Data,
    Code,
    All,
    Result,
    TerminalTrap,
}

pub fn trap(cpu: &mut Cpu) -> Effect {
    cpu.sepc = cpu.pc;
    cpu.reservation = 0;
    if cpu.vector_set == 0 {
        return Effect::TerminalTrap;
    }
    let from_user = cpu.user != 0;
    let saved = if cpu.sstatus & SIE != 0 { SPIE } else { 0 };
    cpu.sstatus = (cpu.sstatus & !(SIE | SPIE | SPP)) | saved | if from_user { 0 } else { SPP };
    cpu.pc = cpu.stvec;
    cpu.user = 0;
    if from_user { Effect::All } else { Effect::None }
}

pub fn execute(cpu: &mut Cpu, ram: &mut [u32], word: u32) -> Result<Effect, Fault> {
    let mut next = cpu.pc.wrapping_add(4);
    let illegal = (2, word);
    let effect = match word & 0x7f {
        0x2f => {
            atomic(cpu, ram, word)?;
            Effect::None
        }
        0x0f if word >> 12 & 7 == 1 => Effect::Code, // FENCE.I
        0x73 if word == 0x73 => {
            if cpu.user != 0 {
                return Err((8, 0));
            }
            if cpu.x[17] == RESULT_CALL {
                return Ok(Effect::Result);
            }
            return Err((9, 0));
        }
        0x73 if word == 0x0010_0073 => return Err((3, cpu.pc)),
        0x73 if cpu.user != 0 => return Err(illegal),
        0x73 if word == 0x1020_0073 => {
            cpu.user = u32::from(cpu.sstatus & SPP == 0);
            let restored = if cpu.sstatus & SPIE != 0 { SIE } else { 0 };
            cpu.sstatus = (cpu.sstatus & !(SIE | SPP)) | SPIE | restored;
            cpu.reservation = 0;
            next = cpu.sepc;
            if cpu.user != 0 {
                Effect::All
            } else {
                Effect::None
            }
        }
        // All rs1/rs2 combinations conservatively fence every translation.
        0x73 if word & 0xfe00_7fff == 0x1200_0073 => Effect::All,
        0x73 => csr(cpu, word)?,
        _ => return Err(illegal),
    };
    cpu.pc = next;
    Ok(effect)
}

fn csr(cpu: &mut Cpu, word: u32) -> Result<Effect, Fault> {
    let op = word >> 12 & 7;
    let source = word >> 15 & 31;
    let operand = if op & 4 == 0 {
        cpu.x[source as usize]
    } else {
        source
    };
    let rd = (word >> 7 & 31) as usize;
    let number = word >> 20;
    let illegal = (2, word);
    let register = match number {
        0x100 => &mut cpu.sstatus,
        0x105 => &mut cpu.stvec,
        0x140 => &mut cpu.sscratch,
        0x141 => &mut cpu.sepc,
        0x142 => &mut cpu.scause,
        0x143 => &mut cpu.stval,
        0x180 => &mut cpu.satp,
        _ => return Err(illegal),
    };
    let old = *register;
    let value = match op & 3 {
        1 => operand,
        2 => old | operand,
        3 => old & !operand,
        _ => return Err(illegal),
    };
    let mut effect = Effect::None;
    // CSRRS/C with x0 or uimm=0 performs no write. A nonzero register
    // containing zero still writes, including for stvec and satp.
    if op & 3 == 1 || source != 0 {
        *register = match number {
            0x100 => {
                if (value ^ old) & (SUM | MXR) != 0 {
                    effect = Effect::Data;
                }
                value & (SIE | SPIE | SPP | SUM | MXR)
            }
            0x105 => {
                cpu.vector_set = 1;
                value & !3 // direct only
            }
            0x141 => value & !3,
            0x180 => {
                cpu.reservation = 0;
                effect = Effect::All;
                if value & sv32::MODE != 0 {
                    value & (sv32::MODE | 0x3f_ffff) // ASIDLEN=0
                } else {
                    0
                }
            }
            _ => value,
        };
    }
    if rd != 0 {
        cpu.x[rd] = old;
    }
    Ok(effect)
}

fn atomic(cpu: &mut Cpu, ram: &mut [u32], word: u32) -> Result<(), Fault> {
    let op = word >> 27; // aq/rl need no extra ordering with one hart and ordinary RAM
    let rs2 = (word >> 20 & 31) as usize;
    let rd = (word >> 7 & 31) as usize;
    let va = cpu.x[(word >> 15 & 31) as usize];
    let rhs = cpu.x[rs2];
    let lr = op == 2;
    if word >> 12 & 7 != 2 || (lr && rs2 != 0) || !matches!(op, 0..=4 | 8 | 12 | 16 | 20 | 24 | 28)
    {
        return Err((2, word));
    }
    if va & 3 != 0 {
        return Err((if lr { 4 } else { 6 }, va));
    }
    // Even an SC without a reservation must pass store checks. This machine
    // sets A/D on the translation of a permitted but unsuccessful SC.
    let access = if lr { Access::Load } else { Access::Store };
    let pa = sv32::walk(ram, cpu, va, access)
        .map_err(|cause| (cause, va))?
        .pa;
    let tag = pa as u32 + 1;
    let valid = core::mem::take(&mut cpu.reservation) == tag;
    let slot = ram.get_mut(pa / 4).ok_or((if lr { 5 } else { 7 }, va))?;
    let old = *slot;
    let result = match op {
        2 => {
            cpu.reservation = tag;
            old
        }
        3 => {
            if valid {
                *slot = rhs;
            }
            u32::from(!valid)
        }
        _ => {
            *slot = match op {
                0 => old.wrapping_add(rhs),
                1 => rhs,
                4 => old ^ rhs,
                8 => old | rhs,
                12 => old & rhs,
                16 => (old as i32).min(rhs as i32) as u32,
                20 => (old as i32).max(rhs as i32) as u32,
                24 => old.min(rhs),
                28 => old.max(rhs),
                _ => return Err((2, word)),
            };
            old
        }
    };
    if rd != 0 {
        cpu.x[rd] = result;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csr_masks_zero_sources_and_context_changes() {
        let mut cpu = Cpu::default();
        cpu.x[1] = u32::MAX;
        let mut run = |word| execute(&mut cpu, &mut [], word).unwrap();
        assert_eq!(run(0x1000_9073), Effect::Data); // sstatus
        assert_eq!(run(0x1410_9073), Effect::None); // sepc
        assert_eq!(run(0x1800_9073), Effect::All); // satp
        assert_eq!(run(0x1800_2073), Effect::None); // read only
        assert_eq!(run(0x1050_7073), Effect::None); // CSRRCI stvec,0
        assert_eq!(cpu.sstatus, SIE | SPIE | SPP | SUM | MXR);
        assert_eq!(cpu.sepc, 0xffff_fffc);
        assert_eq!(cpu.satp, 0x803f_ffff);
        assert_eq!(cpu.vector_set, 0);
        assert_eq!(execute(&mut cpu, &mut [], 0x1051_2073), Ok(Effect::None)); // x2 contains zero
        assert_eq!(cpu.vector_set, 1);
        assert_eq!(cpu.stvec, 0);
        assert_eq!(execute(&mut cpu, &mut [], 0x0000_100f), Ok(Effect::Code));
    }

    #[test]
    fn trap_and_return_restore_status_and_drop_reservations() {
        for user in [0, 1] {
            let mut c = Cpu {
                user,
                sstatus: SIE | SUM,
                pc: 0x1234,
                vector_set: 1,
                reservation: 5,
                ..Cpu::default()
            };
            let effect = if user == 1 { Effect::All } else { Effect::None };
            assert_eq!(trap(&mut c), effect);
            assert_eq!((c.pc, c.user, c.reservation), (0, 0, 0));
            assert_eq!(c.sstatus, SPIE | SUM | if user == 0 { SPP } else { 0 });
            c.reservation = 5;
            assert_eq!(execute(&mut c, &mut [], 0x1020_0073), Ok(effect));
            assert_eq!((c.pc, c.user, c.reservation), (0x1234, user, 0));
            assert_eq!(c.sstatus, SIE | SPIE | SUM);
        }
    }
}
