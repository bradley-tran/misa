//! Execute RV64C directly. The bit lists name source bits in order from
//! the least significant bit of each immediate to the most significant.
use super::{Reference, Stop, Trap, extend};

#[test]
fn every_halfword_matches_rv64c_expansion() {
    use crate::rv64::{Builder, compressed::expand};

    // Empty tables make each data access expose its type and effective
    // address as a fault. Exercise both outcomes of every branch.
    let image = Builder::default().finish(0x1_0000_0002, true);
    let mut direct = Reference::new(&image);
    let mut expanded = Reference::new(&image);
    let nonzero = std::array::from_fn(|i| (i as u64).wrapping_mul(0x9e37_79b9_8000_0044));
    for regs in [[0; 32], nonzero] {
        let mut valid = [0; 3];
        for half in 0..=u16::MAX {
            let word = expand(half);
            if half & 3 == 3 {
                assert_eq!(word, None);
                continue;
            }
            direct.x = regs;
            direct.pc = image.entry;
            expanded.x = regs;
            expanded.pc = image.entry;
            let expected = direct.compressed(half.into());
            assert_eq!(
                word.is_none(),
                expected == Err(Trap(2, half.into())),
                "{half:#06x}"
            );
            if let Some(word) = word {
                valid[usize::from(half & 3)] += 1;
                let result = expanded.standard(word.into(), image.entry + 2);
                assert_eq!(result, expected, "{half:#06x} -> {word:#010x}");
                assert_eq!(expanded.pc, direct.pc, "{half:#06x}");
                assert_eq!(expanded.x, direct.x, "{half:#06x}");
                assert_eq!(expanded.f, direct.f, "{half:#06x}");
            }
        }
        // Legal forms and hints per quadrant, including both FLD/FSD pairs.
        assert_eq!(valid, [14_328, 16_160, 16_255]);
    }
}

impl Reference {
    pub(super) fn compressed(&mut self, h: u64) -> Result<(), Stop> {
        let bits = |positions: &[u32]| {
            positions
                .iter()
                .rev()
                .fold(0, |n, bit| (n << 1) | (h >> bit & 1))
        };
        let d = (h as usize >> 7) & 31;
        let s = (h as usize >> 2) & 31;
        let p = 8 + d % 8;
        let q = 8 + s % 8;
        let a = self.x[p];
        let b = self.x[q];
        let shift = bits(&[2, 3, 4, 5, 6, 12]);
        let imm = extend(shift, 6);
        let illegal = Trap(2, h);
        let mut next = self.pc.wrapping_add(2);
        let mut dest = d;

        let value = match (h & 3, h >> 13) {
            (0, 0) => {
                let n = bits(&[6, 5, 11, 12, 7, 8, 9, 10]) * 4;
                if n == 0 {
                    return Err(illegal);
                }
                dest = q;
                Some(self.x[2].wrapping_add(n))
            }
            (quadrant @ (0 | 2), op @ (1..=3 | 5..=7)) => {
                let load = op < 4;
                let fp = matches!(op, 1 | 5);
                if fp && self.sys.sstatus & 0x6000 == 0 {
                    return Err(illegal);
                }
                let width = if op & 1 == 0 { 4 } else { 8 };
                let offset = match (quadrant, load, width) {
                    (0, _, 4) => bits(&[6, 10, 11, 12, 5]),
                    (0, _, _) => bits(&[10, 11, 12, 5, 6]),
                    (_, true, 4) => bits(&[4, 5, 6, 12, 2, 3]),
                    (_, true, _) => bits(&[5, 6, 12, 2, 3, 4]),
                    (_, false, 4) => bits(&[9, 10, 11, 12, 7, 8]),
                    (_, false, _) => bits(&[10, 11, 12, 7, 8, 9]),
                };
                let base = if quadrant == 0 { a } else { self.x[2] };
                let addr = base.wrapping_add(offset * width as u64);
                if load {
                    dest = if quadrant == 0 { q } else { d };
                    if fp {
                        self.f[dest] = self.read(addr, width, 2)?;
                        self.sys.sstatus |= 0x6000;
                        None
                    } else if dest == 0 {
                        return Err(illegal);
                    } else {
                        let at = self.resolve(addr, width, 2, true)?;
                        Some(extend(self.read_at(at, width), width as u32 * 8))
                    }
                } else {
                    let index = if quadrant == 0 { q } else { s };
                    let src = if fp { self.f[index] } else { self.x[index] };
                    let at = self.resolve(addr, width, 4, !fp)?;
                    object::pod::bytes_of_slice_mut(&mut self.ram)[at..at + width]
                        .copy_from_slice(&src.to_le_bytes()[..width]);
                    self.reservation = None;
                    None
                }
            }
            (1, 0) => Some(self.x[d].wrapping_add(imm)),
            (1, 1) if d != 0 => Some(extend(self.x[d].wrapping_add(imm), 32)),
            (1, 2) => Some(imm),
            (1, 3) if imm == 0 => return Err(illegal),
            (1, 3) if d == 2 => {
                let n = extend(bits(&[6, 2, 5, 3, 4, 12]), 6);
                Some(self.x[2].wrapping_add(n << 4))
            }
            (1, 3) => Some(imm << 12),
            (1, 4) => {
                dest = p;
                Some(match bits(&[10, 11]) {
                    0 => a >> shift,
                    1 => ((a as i64) >> shift) as u64,
                    2 => a & imm,
                    _ => match bits(&[5, 6, 12]) {
                        0 => a.wrapping_sub(b),
                        1 => a ^ b,
                        2 => a | b,
                        3 => a & b,
                        4 => extend(a.wrapping_sub(b), 32),
                        5 => extend(a.wrapping_add(b), 32),
                        _ => return Err(illegal),
                    },
                })
            }
            (1, 5) => {
                let n = bits(&[3, 4, 5, 11, 2, 7, 6, 9, 10, 8, 12]);
                next = self.pc.wrapping_add(extend(n * 2, 12));
                None
            }
            (1, op @ (6 | 7)) => {
                if (a == 0) == (op == 6) {
                    let n = bits(&[3, 4, 10, 11, 2, 5, 6, 12]);
                    next = self.pc.wrapping_add(extend(n * 2, 9));
                }
                None
            }
            (2, 0) => Some(self.x[d] << shift),
            (2, 4) if s != 0 => {
                let src = self.x[s];
                Some(if h & 0x1000 == 0 {
                    src
                } else {
                    self.x[d].wrapping_add(src)
                })
            }
            (2, 4) if d != 0 => {
                let link = next;
                next = self.x[d] & !1;
                dest = 1;
                (h & 0x1000 != 0).then_some(link)
            }
            (2, 4) if h == 0x9002 => return Err(Trap(3, self.pc)),
            _ => return Err(illegal),
        };
        if let Some(value) = value
            && dest != 0
        {
            self.x[dest] = value;
        }
        self.pc = next;
        Ok(())
    }
}
