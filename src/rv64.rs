//! RV64GC programs with fixed Sv39 mappings or guest-managed translation.
use crate::{
    abi::*,
    elf,
    sv39::{self, R, SP, V, W, X},
};
use object::{
    LittleEndian,
    elf::{EF_RISCV_RVC, PF_R, PF_W, PF_X},
    read::elf::FileHeader,
};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(misa_host)]
pub(super) mod bench;
pub mod board;
#[cfg(misa_host)]
mod jit;
#[cfg(misa_host)]
pub mod netbsd;
#[cfg(misa_host)]
mod program;
#[cfg(misa_host)]
pub use program::run;
#[cfg(test)]
mod atomic;
#[cfg(any(misa_host, test))]
mod compressed;
#[cfg(test)]
mod float;
#[cfg(test)]
mod reference;
#[cfg(test)]
mod supervisor;
#[cfg(test)]
mod tests;

const MASK: u64 = PAGE as u64 - 1;
const STACK: u64 = 64 << 10;
const GUARD: u64 = SP - STACK - PAGE as u64;

struct Image {
    entry: u64,
    rvc: bool,
    supervisor: bool,
    ram: Vec<u64>,
}

struct Page<'a> {
    flags: u64,
    offset: usize,
    bytes: &'a [u8],
}

// Retain only ranges into the input file until the entire image, including
// its sparse page tables, has passed validation.
#[derive(Default)]
struct Builder<'a> {
    pages: BTreeMap<u64, Page<'a>>,
    tables: BTreeSet<(u8, u64)>,
}

impl<'a> Builder<'a> {
    fn segment(&mut self, va: u64, size: u64, flags: u64, data: &'a [u8]) -> Result<(), String> {
        // An inclusive last byte permits the very last canonical page.
        let Some(last) = size.checked_sub(1).and_then(|n| va.checked_add(n)) else {
            return Err(format!("invalid RV64 segment extent at {va:#018x}"));
        };
        if !sv39::canonical(va) || !sv39::canonical(last) || (va ^ last) >> 38 != 0 {
            return Err(format!(
                "segment outside canonical Sv39 space at {va:#018x}"
            ));
        }
        let count = (last >> 12) - (va >> 12) + 1;
        if count > (FLAT_PAGES - self.pages.len()) as u64 || data.len() as u64 > size {
            return Err("ELF exceeds RV64 guest RAM".into());
        }
        let mut remaining = data;
        for n in 0..count {
            let base = (va & !MASK) + n * PAGE as u64;
            if base == GUARD || self.pages.contains_key(&base) {
                return Err(format!("overlapping or reserved page at {base:#018x}"));
            }
            for shift in [30, 21] {
                self.tables.insert((shift, base >> shift));
            }
            if 2 + self.pages.len() + self.tables.len() > FLAT_PAGES {
                return Err("ELF and Sv39 tables exceed guest RAM".into());
            }
            let offset = va.saturating_sub(base) as usize;
            let (bytes, rest) = remaining.split_at(remaining.len().min(PAGE - offset));
            self.pages.insert(
                base,
                Page {
                    flags,
                    offset,
                    bytes,
                },
            );
            remaining = rest;
        }
        Ok(())
    }

    fn finish(self, entry: u64, rvc: bool) -> Image {
        let mut ram = vec![0u64; RAM_SIZE / 8];
        // PA 0 is the root. Only packed image and stack frames are mapped.
        let mut next = self.pages.len() + 1;
        for (i, (va, page)) in self.pages.into_iter().enumerate() {
            let mut table = 0;
            for shift in [30, 21] {
                let slot = &mut ram[table + (va as usize >> shift & 511)];
                if *slot == 0 {
                    *slot = (next as u64) << 10 | V;
                    next += 1;
                }
                table = (*slot >> 10) as usize * 512;
            }
            let frame = i + 1;
            ram[table + (va as usize >> 12 & 511)] = (frame as u64) << 10 | V | page.flags;
            let at = frame * PAGE + page.offset;
            object::pod::bytes_of_slice_mut(&mut ram)[at..at + page.bytes.len()]
                .copy_from_slice(page.bytes);
        }
        Image {
            entry,
            rvc,
            supervisor: false,
            ram,
        }
    }
}

impl Image {
    fn load_supervisor(bytes: &[u8]) -> Result<Self, String> {
        let h = elf::rv64_header(bytes)?;
        let mut ram = vec![0u64; RAM_SIZE / 8];
        elf::load_segments(h, bytes, Some(RAM_SIZE as u32), |pa, _, _, data| {
            let start = pa as usize;
            object::pod::bytes_of_slice_mut(&mut ram)[start..start + data.len()]
                .copy_from_slice(data);
            Ok(())
        })?;
        Ok(Self {
            entry: h.e_entry(LittleEndian),
            rvc: h.e_flags(LittleEndian) & EF_RISCV_RVC != 0,
            supervisor: true,
            ram,
        })
    }

    fn load(bytes: &[u8]) -> Result<Self, String> {
        let h = elf::rv64_header(bytes)?;
        let mut builder = Builder::default();
        builder.segment(SP - STACK, STACK, R | W, &[])?;
        elf::load_segments(h, bytes, None, |va, size, flags, data| {
            let mut bits = 0;
            for (flag, perm) in [(PF_R, R), (PF_W, W), (PF_X, X)] {
                if flags & flag != 0 {
                    bits |= perm;
                }
            }
            builder.segment(va, size, bits, data)
        })?;
        Ok(builder.finish(
            h.e_entry(LittleEndian),
            h.e_flags(LittleEndian) & EF_RISCV_RVC != 0,
        ))
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Stop {
    Result(u64),
    Trap(u64, u64),
    Sbi,
    Mmio,
    TimerHandled,
    Budget,
}
