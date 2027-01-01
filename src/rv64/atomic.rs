//! Single-hart RV64A on ordinary RAM. The VP owns RAM for the entire
//! operation, so aq/rl need no additional host synchronization.
use crate::sv39::{self, Access, Context};

pub(super) fn execute(ctx: &mut Context, ram: &mut [u64], word: u32) -> Result<(), (u32, u64)> {
    let op = word >> 27;
    let width = word >> 12 & 7;
    let rd = (word >> 7 & 31) as usize;
    let rs2 = (word >> 20 & 31) as usize;
    let lr = op == 2;
    if !matches!(width, 2 | 3)
        || !matches!(op, 0..=4 | 8 | 12 | 16 | 20 | 24 | 28)
        || (lr && rs2 != 0)
    {
        return Err((2, word.into()));
    }
    let va = ctx.x[(word >> 15 & 31) as usize];
    if va & ((1 << width) - 1) != 0 {
        return Err((if lr { 4 } else { 6 }, va));
    }
    // Even a failed SC must pass the store checks. Like RV32 we set A/D
    // for any permitted SC, whether or not it writes the destination.
    let access = if lr { Access::Load } else { Access::Store };
    let pa = sv39::walk(ram, &ctx.sys, va, access)
        .map_err(|cause| (cause, va))?
        .pa;
    let slot = ram.get_mut(pa / 8).ok_or((if lr { 5 } else { 7 }, va))?;
    let tag = pa as u32 | width;
    let valid = core::mem::take(&mut ctx.reservation) == tag;
    let shift = (pa & 4) * 8;
    let mask = if width == 2 {
        u32::MAX as u64
    } else {
        u64::MAX
    };
    let old = (*slot >> shift) & mask;
    let rhs = ctx.x[rs2] & mask;
    let signed = |n: u64| {
        if width == 2 {
            n as i32 as i64
        } else {
            n as i64
        }
    };
    let result = match op {
        2 => {
            ctx.reservation = tag;
            signed(old) as u64
        }
        3 if !valid => 1,
        _ => {
            let new = match op {
                0 => old.wrapping_add(rhs),
                1 | 3 => rhs,
                4 => old ^ rhs,
                8 => old | rhs,
                12 => old & rhs,
                16 => signed(old).min(signed(rhs)) as u64,
                20 => signed(old).max(signed(rhs)) as u64,
                24 => old.min(rhs),
                28 => old.max(rhs),
                _ => return Err((2, word.into())),
            };
            // A word can occupy either half of the aligned RAM slot.
            *slot = (*slot & !(mask << shift)) | ((new & mask) << shift);
            if op == 3 { 0 } else { signed(old) as u64 }
        }
    };
    if rd != 0 {
        ctx.x[rd] = result;
    }
    Ok(())
}
