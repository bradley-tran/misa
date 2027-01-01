//! Single-hart RV64 supervisor operations. The caller applies the returned
//! invalidation before looking up the next PC.
use crate::{
    abi::{self, RESULT_CALL},
    guest::Effect,
    sv39::{Context, FS, MODE, PPN},
};

const SIE: u64 = abi::SIE as u64;
const SPIE: u64 = abi::SPIE as u64;
const SPP: u64 = abi::SPP as u64;
const ACCESS: u64 = (abi::SUM | abi::MXR) as u64;
const STATUS: u64 = SIE | SPIE | SPP | ACCESS | FS;

pub fn trap(ctx: &mut Context) -> Effect {
    let sys = &mut ctx.sys;
    sys.sepc = ctx.exec.key;
    sys.scause = ctx.exec.fault_kind.into();
    sys.stval = ctx.fault_value;
    ctx.reservation = 0;
    if sys.vector_set == 0 {
        return Effect::TerminalTrap;
    }
    let user = sys.user != 0;
    let saved = if sys.sstatus & SIE != 0 { SPIE } else { 0 };
    sys.sstatus = (sys.sstatus & !(SIE | SPIE | SPP)) | saved | if user { 0 } else { SPP };
    sys.user = 0;
    ctx.exec.key = sys.stvec;
    if user { Effect::All } else { Effect::None }
}

pub fn execute(ctx: &mut Context, word: u32) -> Result<Effect, (u32, u64)> {
    let sys = &mut ctx.sys;
    let illegal = (2, u64::from(word));
    if word == 0x73 {
        return if sys.user != 0 {
            Err((8, 0))
        } else if ctx.x[17] == u64::from(RESULT_CALL) {
            Ok(Effect::Result)
        } else {
            Err((9, 0))
        };
    }
    if sys.user != 0 {
        return Err(illegal);
    }
    if word == 0x1020_0073 {
        sys.user = u32::from(sys.sstatus & SPP == 0);
        let restored = if sys.sstatus & SPIE != 0 { SIE } else { 0 };
        sys.sstatus = (sys.sstatus & !(SIE | SPP)) | SPIE | restored;
        ctx.reservation = 0;
        ctx.exec.key = sys.sepc;
        return Ok(if sys.user != 0 {
            Effect::All
        } else {
            Effect::None
        });
    }
    let effect = if word & 0xfe00_7fff == 0x1200_0073 {
        // Every rs1/rs2 combination conservatively fences the whole hart.
        Effect::All
    } else {
        csr(ctx, word).ok_or(illegal)?
    };
    ctx.exec.key = ctx.exec.key.wrapping_add(4);
    Ok(effect)
}

fn csr(ctx: &mut Context, word: u32) -> Option<Effect> {
    let sys = &mut ctx.sys;
    let op = word >> 12 & 7;
    let rs = (word >> 15 & 31) as usize;
    let rd = (word >> 7 & 31) as usize;
    let src = if op < 4 { ctx.x[rs] } else { rs as u64 };
    let number = word >> 20;
    let slot = match number {
        0x100 => &mut sys.sstatus,
        0x105 => &mut sys.stvec,
        0x140 => &mut sys.sscratch,
        0x141 => &mut sys.sepc,
        0x142 => &mut sys.scause,
        0x143 => &mut sys.stval,
        0x180 => &mut sys.satp,
        _ => return None,
    };
    let mut old = *slot;
    if number == 0x100 {
        old |= 2 << 32; // UXLEN = 64
        if old & FS == FS {
            old |= 1 << 63; // SD
        }
    }
    let value = match op & 3 {
        1 => src,
        2 => old | src,
        3 => old & !src,
        _ => return None,
    };
    let mut effect = Effect::None;
    // Only the encoded zero source suppresses a set/clear write.
    if op & 3 == 1 || rs != 0 {
        *slot = match number {
            0x100 => {
                if (value ^ old) & ACCESS != 0 {
                    effect = Effect::Data;
                }
                value & STATUS
            }
            0x105 => {
                sys.vector_set = 1;
                value & !3
            }
            0x141 => value & if ctx.rvc != 0 { !1 } else { !3 },
            0x180 if matches!(value >> 60, 0 | 8) => {
                ctx.reservation = 0;
                effect = Effect::All;
                if value & MODE != 0 {
                    MODE | (value & PPN)
                } else {
                    0
                }
            }
            0x180 => old, // unsupported mode ignores the entire write
            _ => value,
        };
    }
    if rd != 0 {
        ctx.x[rd] = old;
    }
    Some(effect)
}
