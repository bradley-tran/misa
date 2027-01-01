//! RV64F/D register operations and the three unprivileged FP CSRs.
//! All state belongs to the VP. SoftFloat returns flags with each result.
use crate::sv39::{Context, FS};

#[rustfmt::skip]
#[allow(clippy::all)]
#[path = "../../vendor/softfloat-pure/src/softfloat/mod.rs"]
mod softfloat;
use softfloat::*;

const BOX: u64 = 0xffff_ffff_0000_0000;
const TINY: u8 = softfloat_tininess_afterRounding;

fn unbox(bits: u64) -> float32_t {
    float32_t::from_bits(if bits >= BOX {
        bits as u32
    } else {
        defaultNaNF32UI
    })
}

enum Dest {
    X(u64),
    F(u64),
}
use Dest::*;

fn single((v, flags): (float32_t, u8)) -> (Dest, u8) {
    (F(BOX | u64::from(v.v)), flags)
}

fn double((v, flags): (float64_t, u8)) -> (Dest, u8) {
    (F(v.v), flags)
}

// FCVT.WU also sign-extends its 32-bit result on RV64.
fn integer((v, flags): (impl Into<i128>, u8), word: bool) -> (Dest, u8) {
    let bits = v.into() as u64;
    (X(if word { bits as i32 as u64 } else { bits }), flags)
}

fn compare((v, flags): (bool, u8)) -> (Dest, u8) {
    (X(u64::from(v)), flags)
}

fn csr(ctx: &mut Context, addr: u32, op: u32, rs1: usize) -> Option<u64> {
    let (shift, mask) = match addr {
        1 => (0, 31),
        2 => (5, 7),
        3 => (0, 255),
        _ => return None,
    };
    let old = (ctx.fcsr >> shift) & mask;
    let src = if op < 4 {
        ctx.x[rs1] as u32
    } else {
        rs1 as u32
    };
    let new = match op {
        1 | 5 => src,
        2 | 3 | 6 | 7 if rs1 == 0 => return Some(old.into()),
        2 | 6 => old | src,
        3 | 7 => old & !src,
        _ => return None,
    };
    ctx.fcsr = (ctx.fcsr & !(mask << shift)) | ((new & mask) << shift);
    ctx.sys.sstatus |= FS;
    Some(old.into())
}

// Sign injection and min/max act on either width. The inputs are aligned
// with the sign in bit 63, so the same magnitude ordering works for both.
fn select(a: u64, b: u64, minmax: bool, mode: u32, nan: u64) -> Option<(u64, u8)> {
    const SIGN: u64 = 1 << 63;
    if !minmax {
        let sign = match mode {
            0 => b,
            1 => !b,
            2 => a ^ b,
            _ => return None,
        };
        return Some(((a & !SIGN) | (sign & SIGN), 0));
    }
    if mode > 1 {
        return None;
    }
    // The only fraction bit set in a canonical NaN is the quiet bit.
    let infinity = nan & (nan - 1);
    let (ma, mb) = (a & !SIGN, b & !SIGN);
    let flags = if (infinity < ma && ma < nan) || (infinity < mb && mb < nan) {
        softfloat_flag_invalid
    } else {
        0
    };
    let value = match (ma > infinity, mb > infinity) {
        (true, true) => nan,
        (true, false) => b,
        (false, true) => a,
        (false, false) => {
            // Negative magnitudes sort in reverse order, including -0 < +0.
            let key = |v: u64| if v & SIGN != 0 { !v } else { v | SIGN };
            if (key(a) < key(b)) == (mode == 0) {
                a
            } else {
                b
            }
        }
    };
    Some((value, flags))
}

// None means illegal instruction. Decode before committing any destination
// or flags, including when rd aliases a source or the integer result is x0.
pub(super) fn execute(ctx: &mut Context, word: u32) -> Option<()> {
    if ctx.sys.sstatus & FS == 0 {
        return None;
    }
    let op = word & 127;
    let rd = (word >> 7 & 31) as usize;
    let f = word >> 12 & 7;
    let rs1 = (word >> 15 & 31) as usize;
    let rs2 = (word >> 20 & 31) as usize;
    let top = word >> 25;
    let rm = || {
        let mode = if f == 7 { ctx.fcsr >> 5 } else { f };
        (mode <= 4).then_some(mode as u8)
    };
    let (a, b) = (ctx.f[rs1], ctx.f[rs2]);
    let (s, t) = (unbox(a), unbox(b));
    let (d, e) = (float64_t::from_bits(a), float64_t::from_bits(b));
    let x = ctx.x[rs1];
    let (dest, flags) = match op {
        0x73 => (X(csr(ctx, word >> 20, f, rs1)?), 0),
        0x43 | 0x47 | 0x4b | 0x4f => {
            // Negate operands before the fused operation for directed
            // rounding, signed zero, and the zero-product special case.
            let c = ctx.f[(word >> 27) as usize];
            match top & 3 {
                0 => {
                    let mut lhs = s;
                    let mut addend = unbox(c);
                    lhs.v ^= (op & 8) << 28;
                    addend.v ^= (op & 4) << 29;
                    single(f32_mulAdd(lhs, t, addend, rm()?, TINY))
                }
                1 => {
                    let lhs = float64_t::from_bits(a ^ (u64::from(op & 8) << 60));
                    let addend = float64_t::from_bits(c ^ (u64::from(op & 4) << 61));
                    double(f64_mulAdd(lhs, e, addend, rm()?, TINY))
                }
                _ => return None,
            }
        }
        0x53 => match top {
            0x00 => single(f32_add(s, t, rm()?, TINY)),
            0x01 => double(f64_add(d, e, rm()?, TINY)),
            0x04 => single(f32_sub(s, t, rm()?, TINY)),
            0x05 => double(f64_sub(d, e, rm()?, TINY)),
            0x08 => single(f32_mul(s, t, rm()?, TINY)),
            0x09 => double(f64_mul(d, e, rm()?, TINY)),
            0x0c => single(f32_div(s, t, rm()?, TINY)),
            0x0d => double(f64_div(d, e, rm()?, TINY)),
            0x2c if rs2 == 0 => single(f32_sqrt(s, rm()?, TINY)),
            0x2d if rs2 == 0 => double(f64_sqrt(d, rm()?, TINY)),
            0x10 | 0x14 => {
                let (v, flags) = select(
                    u64::from(s.v) << 32,
                    u64::from(t.v) << 32,
                    top == 0x14,
                    f,
                    u64::from(defaultNaNF32UI) << 32,
                )?;
                (F(BOX | (v >> 32)), flags)
            }
            0x11 | 0x15 => {
                let (v, flags) = select(a, b, top == 0x15, f, defaultNaNF64UI)?;
                (F(v), flags)
            }
            0x20 if rs2 == 1 => single(f64_to_f32(d, rm()?, TINY)),
            0x21 if rs2 == 0 => {
                rm()?;
                double(f32_to_f64(s))
            }
            0x50 => compare(match f {
                0 => f32_le(s, t),
                1 => f32_lt(s, t),
                2 => f32_eq(s, t),
                _ => return None,
            }),
            0x51 => compare(match f {
                0 => f64_le(d, e),
                1 => f64_lt(d, e),
                2 => f64_eq(d, e),
                _ => return None,
            }),
            0x60 => match rs2 {
                0 => integer(f32_to_i32(s, rm()?, true), true),
                1 => integer(f32_to_ui32(s, rm()?, true), true),
                2 => integer(f32_to_i64(s, rm()?, true), false),
                3 => integer(f32_to_ui64(s, rm()?, true), false),
                _ => return None,
            },
            0x61 => match rs2 {
                0 => integer(f64_to_i32(d, rm()?, true), true),
                1 => integer(f64_to_ui32(d, rm()?, true), true),
                2 => integer(f64_to_i64(d, rm()?, true), false),
                3 => integer(f64_to_ui64(d, rm()?, true), false),
                _ => return None,
            },
            0x68 => single(match rs2 {
                0 => i32_to_f32(x as i32, rm()?, TINY),
                1 => ui32_to_f32(x as u32, rm()?, TINY),
                2 => i64_to_f32(x as i64, rm()?, TINY),
                3 => ui64_to_f32(x, rm()?, TINY),
                _ => return None,
            }),
            0x69 => {
                let mode = rm()?;
                double(match rs2 {
                    0 => (i32_to_f64(x as i32), 0),
                    1 => (ui32_to_f64(x as u32), 0),
                    2 => i64_to_f64(x as i64, mode, TINY),
                    3 => ui64_to_f64(x, mode, TINY),
                    _ => return None,
                })
            }
            // FMV.X.W transfers the raw low word even for a malformed box.
            0x70 if rs2 == 0 && f == 0 => (X(a as i32 as u64), 0),
            0x71 if rs2 == 0 && f == 0 => (X(a), 0),
            0x70 if rs2 == 0 && f == 1 => (X(f32_classify(s).into()), 0),
            0x71 if rs2 == 0 && f == 1 => (X(f64_classify(d).into()), 0),
            0x78 if rs2 == 0 && f == 0 => (F(BOX | x), 0),
            0x79 if rs2 == 0 && f == 0 => (F(x), 0),
            _ => return None,
        },
        _ => return None,
    };
    match dest {
        F(bits) => {
            ctx.f[rd] = bits;
            ctx.sys.sstatus |= FS;
        }
        X(bits) if rd != 0 => ctx.x[rd] = bits,
        X(_) => {}
    }
    if u32::from(flags) & !ctx.fcsr != 0 {
        ctx.sys.sstatus |= FS;
        ctx.fcsr |= u32::from(flags);
    }
    Some(())
}
