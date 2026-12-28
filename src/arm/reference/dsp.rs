//! Scalar ARMv5TE arithmetic using widened signed intermediates.
use super::*;

fn half(value: u32, top: bool) -> i64 {
    let bits = if top { value >> 16 } else { value };
    i64::from(bits as i16)
}

impl State {
    fn saturate(&mut self, value: i64) -> i64 {
        let result = value.clamp(i32::MIN.into(), i32::MAX.into());
        self.q |= u8::from(value != result);
        result
    }

    pub(super) fn dsp(&mut self, word: u32) -> Result<(), Stop> {
        let invalid = Stop::Instruction(word);
        let a = (word >> 16 & 15) as usize;
        let b = (word >> 12 & 15) as usize;
        let s = (word >> 8 & 15) as usize;
        let m = (word & 15) as usize;
        if a == 15 || b == 15 || s == 15 || m == 15 {
            return Err(invalid);
        }
        let lhs = i64::from(self.r[m] as i32);
        if word >> 4 & 255 == 5 {
            let mut rhs = i64::from(self.r[a] as i32);
            if word & (1 << 22) != 0 {
                rhs = self.saturate(rhs * 2);
            }
            if word & (1 << 21) != 0 {
                rhs = -rhs;
            }
            self.r[b] = self.saturate(lhs + rhs) as u32;
            return Ok(());
        }

        let rhs = half(self.r[s], word & 64 != 0);
        let pair = half(self.r[m], word & 32 != 0) * rhs;
        let wide = (lhs * rhs) >> 16;
        // Decode the opcode byte and bits 7,5,4. Bit 6 selects the Rs half.
        let addend = match (word >> 20 & 255, word >> 4 & 0xb) {
            (0x10, 8 | 10) => pair,
            (0x12, 8) => wide,
            (0x14, 8 | 10) if a != b => {
                let acc = u64::from(self.r[a]) << 32 | u64::from(self.r[b]);
                let result = acc.wrapping_add_signed(pair);
                self.r[b] = result as u32;
                self.r[a] = (result >> 32) as u32;
                return Ok(());
            }
            (0x16, 8 | 10) if b == 0 => {
                self.r[a] = pair as u32;
                return Ok(());
            }
            (0x12, 10) if b == 0 => {
                self.r[a] = wide as u32;
                return Ok(());
            }
            _ => return Err(invalid),
        };
        let sum = addend + i64::from(self.r[b] as i32);
        self.q |= u8::from(i32::try_from(sum).is_err());
        self.r[a] = sum as u32;
        Ok(())
    }
}
