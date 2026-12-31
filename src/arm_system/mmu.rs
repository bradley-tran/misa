//! ARM926EJ-S short descriptors, with FCSE disabled. Walking never changes
//! guest state. Speculative probes for cache eligibility cannot deliver faults.
use super::{System, USR};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mapping {
    pub pa: usize,
    pub writable: bool,
}

// Fault codes use c5[7:4] for valid domains, zero otherwise.
pub fn walk(ram: &[u32], sys: &System, va: u32, write: bool) -> Result<Mapping, u32> {
    let hit = translate(ram, sys, va, write)?;
    if hit.pa / 4 >= ram.len() {
        return Err(8);
    }
    Ok(hit)
}

// Data refills may route an authorized physical address to a device.
// Table reads, instruction fetches and cache probes always require RAM.
pub fn translate(ram: &[u32], sys: &System, va: u32, write: bool) -> Result<Mapping, u32> {
    translate_as(ram, sys, va, write, false)
}

pub fn translate_as(
    ram: &[u32],
    sys: &System,
    va: u32,
    write: bool,
    force_user: bool,
) -> Result<Mapping, u32> {
    let cp = &sys.cp;
    let (physical, writable) = if cp.c1 & 1 == 0 {
        (va, true)
    } else {
        let root = (cp.ttbr & 0xffff_c000) | ((va >> 20) * 4);
        let first = *ram.get((root >> 2) as usize).ok_or(12u32)?;
        let domain = first >> 5 & 15;
        let d = domain << 4;
        let (base, ap, page) = match first & 3 {
            0 => return Err(5),
            2 => (first & 0xfff0_0000 | va & 0xfffff, first >> 10, 0),
            kind => {
                let fine = kind == 3;
                let addr = if fine {
                    first & 0xffff_f000 | (va >> 8 & 0xffc)
                } else {
                    first & 0xffff_fc00 | (va >> 10 & 0x3fc)
                };
                let second = *ram.get((addr >> 2) as usize).ok_or(d | 14)?;
                let (mask, part) = match second & 3 {
                    1 => (0xffff, va >> 14 & 3),
                    2 => (0xfff, va >> 10 & 3),
                    3 if fine => (0x3ff, 0),
                    _ => return Err(d | 7),
                };
                (second & !mask | va & mask, second >> (4 + 2 * part), 2)
            }
        };
        let privileged = !force_user && sys.mode() != USR;
        let (can_read, can_write) = match cp.domains >> (domain * 2) & 3 {
            3 => (true, true),
            1 => match ap & 3 {
                0 => (
                    match cp.c1 >> 8 & 3 {
                        1 => privileged,
                        2 => true,
                        _ => false,
                    },
                    false,
                ),
                1 => (privileged, privileged),
                2 => (true, privileged),
                _ => (true, true),
            },
            _ => return Err(d | 9 | page),
        };
        if !can_read || (write && !can_write) {
            return Err(d | 13 | page);
        }
        (base, can_write)
    };
    Ok(Mapping {
        pa: physical as usize,
        writable,
    })
}

// Check both descriptor types before using one walk per section. These
// speculative reads never set fault state, even if the other half is denied.
pub fn section_pair(ram: &[u32], sys: &System, va: u32) -> Option<Mapping> {
    if sys.cp.c1 & 1 == 0 {
        return None;
    }
    let base = va & !0x1f_ffff;
    let first = ((sys.cp.ttbr & 0xffff_c000) >> 2 | base >> 20) as usize;
    if ram.get(first)? & 3 != 2 || ram.get(first + 1)? & 3 != 2 {
        return None;
    }
    let low = walk(ram, sys, base, false).ok()?;
    let high = walk(ram, sys, base + 0x10_0000, false).ok()?;
    (low.pa.is_multiple_of(2 << 20)
        && low.pa + (2 << 20) <= core::mem::size_of_val(ram)
        && high.pa == low.pa + (1 << 20)
        && high.writable == low.writable)
        .then_some(low)
}

// A 4 KiB cache entry must describe all four 1 KiB translations, including
// their physical offsets. Fine tables can map each quarter independently.
pub fn whole_page(ram: &[u32], sys: &System, va: u32, hit: Mapping) -> bool {
    if sys.cp.c1 & 1 == 0 {
        return true;
    }
    let base = hit.pa & !4095;
    (0..4).all(|i| {
        let offset = i * 1024;
        walk(ram, sys, va & !4095 | offset, false)
            == Ok(Mapping {
                pa: base + offset as usize,
                writable: hit.writable,
            })
    })
}
