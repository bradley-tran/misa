//! Test-only RV32I interpreter. Decode raw words here, independently of
//! the translator. Virtual pages have no TLB, PTEs or shared Sv32 walker.
use crate::{
    abi::*,
    elf::Image,
    sv32::{R, W, X},
};

type Fault = (u32, u32); // cause, value

struct Reference {
    memory: Image,
    pc: u32,
    x: [u32; 32],
    trap: [u32; 3],
}

fn sign(value: u32, bits: u32) -> u32 {
    ((value << (32 - bits)) as i32 >> (32 - bits)) as u32
}

impl Reference {
    fn new(memory: Image) -> Self {
        let mut x = [0; 32];
        x[2] = 0x8000_0000;
        Self {
            pc: memory.entry,
            x,
            trap: [0; 3],
            memory,
        }
    }

    fn read(&self, va: u32, width: usize, fetch: bool) -> Result<u32, Fault> {
        if !(va as usize).is_multiple_of(width) {
            return Err((if fetch { 0 } else { 4 }, va));
        }
        let (permission, cause) = if fetch { (X, 12) } else { (R, 13) };
        let page = self
            .memory
            .pages
            .get(&(va & !4095))
            .filter(|p| p.flags & permission != 0)
            .ok_or((cause, va))?;
        let start = va as usize & 4095;
        let mut bytes = [0; 4];
        bytes[..width].copy_from_slice(&page.bytes[start..start + width]);
        Ok(u32::from_le_bytes(bytes))
    }

    fn write(&mut self, va: u32, width: usize, value: u32) -> Result<(), Fault> {
        if !(va as usize).is_multiple_of(width) {
            return Err((6, va));
        }
        let page = self
            .memory
            .pages
            .get_mut(&(va & !4095))
            .filter(|p| p.flags & W != 0)
            .ok_or((15, va))?;
        let start = va as usize & 4095;
        page.bytes[start..start + width].copy_from_slice(&value.to_le_bytes()[..width]);
        Ok(())
    }

    fn step(&mut self) -> Option<Outcome> {
        match self.execute() {
            Ok(result) => result,
            Err((cause, value)) => {
                self.trap = [self.pc, cause, value];
                Some(Outcome::Trap)
            }
        }
    }

    fn execute(&mut self) -> Result<Option<Outcome>, Fault> {
        let w = self.read(self.pc, 4, true)?;
        let op = w & 127;
        let rd = (w >> 7 & 31) as usize;
        let a = self.x[(w >> 15 & 31) as usize];
        let b = self.x[(w >> 20 & 31) as usize];
        let f = w >> 12 & 7;
        let hi = w >> 25;
        let imm = sign(w >> 20, 12);
        let link = self.pc.wrapping_add(4);
        let mut next = link;
        let illegal = (2, w);
        let value = match op {
            0x37 => Some(w & !4095),
            0x17 => Some(self.pc.wrapping_add(w & !4095)),
            0x6f => {
                let offset =
                    (w >> 31 << 20) | (w & 0xff000) | (w >> 20 & 1) << 11 | (w >> 21 & 1023) << 1;
                next = self.pc.wrapping_add(sign(offset, 21));
                Some(link)
            }
            0x67 if f == 0 => {
                next = a.wrapping_add(imm) & !1;
                Some(link)
            }
            0x63 => {
                let taken = match f {
                    0 => a == b,
                    1 => a != b,
                    4 => (a as i32) < b as i32,
                    5 => (a as i32) >= b as i32,
                    6 => a < b,
                    7 => a >= b,
                    _ => return Err(illegal),
                };
                if taken {
                    let offset = (w >> 31 << 12)
                        | (w >> 7 & 1) << 11
                        | (w >> 25 & 63) << 5
                        | (w >> 8 & 15) << 1;
                    next = self.pc.wrapping_add(sign(offset, 13));
                }
                None
            }
            3 if matches!(f, 0..=2 | 4 | 5) => {
                let width = 1 << (f & 3);
                let raw = self.read(a.wrapping_add(imm), width, false)?;
                Some(if f < 4 {
                    sign(raw, width as u32 * 8)
                } else {
                    raw
                })
            }
            0x23 if f <= 2 => {
                let displacement = sign(hi << 5 | rd as u32, 12);
                self.write(a.wrapping_add(displacement), 1 << f, b)?;
                None
            }
            0x13 | 0x33 => {
                let rhs = if op == 0x13 { imm } else { b };
                let variant = if op == 0x13 && f != 1 && f != 5 {
                    0
                } else {
                    hi
                };
                Some(match (f, variant) {
                    (0, 0) => a.wrapping_add(rhs),
                    (0, 32) => a.wrapping_sub(rhs),
                    (1, 0) => a.wrapping_shl(rhs),
                    (2, 0) => ((a as i32) < rhs as i32) as u32,
                    (3, 0) => (a < rhs) as u32,
                    (4, 0) => a ^ rhs,
                    (5, 0) => a.wrapping_shr(rhs),
                    (5, 32) => (a as i32).wrapping_shr(rhs) as u32,
                    (6, 0) => a | rhs,
                    (7, 0) => a & rhs,
                    _ => return Err(illegal),
                })
            }
            0x0f if f == 0 => None,
            _ if w == 0x73 && self.x[17] == RESULT_CALL => {
                return Ok(Some(Outcome::Result(self.x[10])));
            }
            _ if w == 0x73 => return Err((9, 0)),
            _ if w == 0x0010_0073 => return Err((3, self.pc)),
            _ => return Err(illegal),
        };
        if next & 3 != 0 {
            return Err((0, next));
        }
        if let Some(value) = value
            && rd != 0
        {
            self.x[rd] = value;
        }
        self.pc = next;
        Ok(None)
    }
}

const CHECKSUM: &[u8] = include_bytes!("../tests/fixtures/checksum.elf");

#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod whp;

#[test]
fn compiled_checksum() {
    let mut reference = Reference::new(Image::load(CHECKSUM).unwrap());
    let mut called = false;
    let mut returned = false;
    for _ in 0..10_000 {
        called |= reference.pc == 0x11000;
        returned |= called && reference.pc >> 12 == 0x10;
        if let Some(outcome) = reference.step() {
            assert_eq!(outcome, Outcome::Result(0x6b5a_d6ad));
            assert!(called && returned);
            assert_eq!(reference.read(0x12100, 4, false).unwrap(), 0x6b5a_d6ad);
            return;
        }
    }
    panic!("checksum timed out");
}
