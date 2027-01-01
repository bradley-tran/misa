//! Independent, format-generic interpreter backed by a second software FPU.
use super::{Reference, Stop, Trap, extend};
use era2m_softfloat::{
    F32Traits, F64Traits, FPState, Float, FloatBitsType, FloatTraits, FpPolicy, RoundingMode, Sign,
};
use std::cmp::Ordering;

fn operand<T: FloatTraits>(raw: u64) -> Float<T> {
    if T::MANT_BITS == 23 && raw >> 32 != 0xffff_ffff {
        Float::quiet_nan()
    } else {
        Float::from_bits(T::Bits::from_u64(raw))
    }
}

impl Reference {
    pub(super) fn floating(&mut self, w: u64) -> Result<Option<u64>, Stop> {
        match w >> 25 & 3 {
            0 => self.calculate::<F32Traits>(w),
            1 => self.calculate::<F64Traits>(w),
            _ => Err(Trap(2, w)),
        }
    }

    fn calculate<T: FloatTraits>(&mut self, w: u64) -> Result<Option<u64>, Stop> {
        let illegal = Trap(2, w);
        let op = w & 0x7f;
        let rd = (w >> 7 & 31) as usize;
        let mode = w >> 12 & 7;
        let left = (w >> 15 & 31) as usize;
        let right = (w >> 20 & 31) as usize;
        let fun = w >> 27;
        let narrow = T::MANT_BITS == 23;
        let boxing = if narrow { 0xffff_ffff_0000_0000 } else { 0 };
        let a = operand::<T>(self.f[left]);
        let b = operand::<T>(self.f[right]);
        let x = self.x[left];
        // For non-rounding instructions the mode bits select a sub-operation.
        let rounding = if op == 0x53 && matches!(fun, 4 | 5 | 20 | 28 | 30) {
            RoundingMode::TiesToEven
        } else {
            match if mode == 7 {
                u64::from(self.fcsr >> 5)
            } else {
                mode
            } {
                0 => RoundingMode::TiesToEven,
                1 => RoundingMode::TowardZero,
                2 => RoundingMode::TowardNegative,
                3 => RoundingMode::TowardPositive,
                4 => RoundingMode::TiesToAway,
                _ => return Err(illegal),
            }
        };
        let mut state = FPState::new(rounding, FpPolicy::RISCV);
        let env = Some(&mut state);
        let value = match (op, fun) {
            (0x43 | 0x47 | 0x4b | 0x4f, third) => {
                let c = operand::<T>(self.f[third as usize]);
                let factor = if matches!(op, 0x4b | 0x4f) {
                    b.neg()
                } else {
                    b
                };
                let term = if matches!(op, 0x47 | 0x4f) {
                    c.neg()
                } else {
                    c
                };
                a.fused_mul_add(&factor, &term, None, env)
            }
            (_, 0) => a.add(&b, None, env),
            (_, 1) => a.sub(&b, None, env),
            (_, 2) => a.mul(&b, None, env),
            (_, 3) => a.div(&b, None, env),
            (_, 4) => {
                let neg = match mode {
                    0 => b.sign() == Sign::Negative,
                    1 => b.sign() == Sign::Positive,
                    2 => a.sign() != b.sign(),
                    _ => return Err(illegal),
                };
                if neg { a.abs().neg() } else { a.abs() }
            }
            (_, 5) if mode <= 1 => {
                let max = mode == 1;
                match a.compare_quiet(&b, env) {
                    None if a.is_nan() && b.is_nan() => Float::quiet_nan(),
                    None if a.is_nan() => b,
                    None => a,
                    Some(Ordering::Equal) if a.is_zero() => Float::zero(if max {
                        a.is_negative_zero() && b.is_negative_zero()
                    } else {
                        a.is_negative_zero() || b.is_negative_zero()
                    }),
                    Some(order) if order.is_gt() == max => a,
                    Some(_) => b,
                }
            }
            (_, 8) if narrow && right == 1 => {
                operand::<F64Traits>(self.f[left]).convert_to_float(None, env)
            }
            (_, 8) if !narrow && right == 0 => {
                operand::<F32Traits>(self.f[left]).convert_to_float(None, env)
            }
            (_, 11) if right == 0 => a.sqrt(None, env),
            (_, 20) => {
                let test = match mode {
                    0 => a.compare_signaling(&b, env).is_some_and(Ordering::is_le),
                    1 => a.compare_signaling(&b, env) == Some(Ordering::Less),
                    2 => a.compare_quiet(&b, env) == Some(Ordering::Equal),
                    _ => return Err(illegal),
                };
                self.fcsr |= state.status_flags.bits();
                return Ok(Some(test.into()));
            }
            (_, 24) if right < 4 => {
                let width = if right < 2 { 32 } else { 64 };
                let (lo, hi) = if right & 1 == 0 {
                    let n = 1i128 << (width - 1);
                    (-n, n - 1)
                } else {
                    (0, (1i128 << width) - 1)
                };
                let saturated = if a.is_nan() || a.sign() == Sign::Positive {
                    hi
                } else {
                    lo
                };
                let result = a.to_fixed(0, lo, hi, true, None, env).unwrap_or(saturated);
                self.fcsr |= state.status_flags.bits();
                return Ok(Some(extend(result as u64, width)));
            }
            (_, 26) => match right {
                0 => Float::from_i32(x as i32, None, env),
                1 => Float::from_u32(x as u32, None, env),
                2 => Float::from_i64(x as i64, None, env),
                3 => Float::from_u64(x, None, env),
                _ => return Err(illegal),
            },
            (_, 28) if right == 0 && mode == 0 => {
                return Ok(Some(extend(self.f[left], if narrow { 32 } else { 64 })));
            }
            (_, 28) if right == 0 && mode == 1 => return Ok(Some(1 << a.class() as u32)),
            (_, 30) if right == 0 && mode == 0 => Float::from_bits(T::Bits::from_u64(x)),
            _ => return Err(illegal),
        };
        self.f[rd] = value.bits().to_u64() | boxing;
        self.fcsr |= state.status_flags.bits();
        Ok(None)
    }
}
