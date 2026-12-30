//! Single-hart Bare and Sv32 translation. Guest physical addresses name
//! RAM or device registers, never the partition's own structures.
use crate::abi::{Cpu, MXR, SUM};

pub const V: u32 = 1;
pub const R: u32 = 2;
pub const W: u32 = 4;
pub const X: u32 = 8;
const U: u32 = 16;
pub const A: u32 = 64;
pub const D: u32 = 128;
pub const MODE: u32 = 1 << 31;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Access {
    Fetch,
    #[allow(
        dead_code,
        reason = "only the separately linked runtime performs guest loads"
    )]
    Load,
    Store,
}

#[derive(Debug, PartialEq)]
pub struct Mapping {
    pub pa: usize,
    pub writable: bool,
}

// Error values are RISC-V scause codes. A PTE outside RAM is an access
// fault. A malformed or permission-denied translation is a page fault.
pub fn walk(ram: &mut [u32], cpu: &Cpu, va: u32, access: Access) -> Result<Mapping, u32> {
    translate(ram, cpu, va, access, false)
}

// Only the disk-equipped data refill path can opt in to word MMIO. Instruction
// fetches, page table reads, LR/SC and AMOs always require ordinary RAM.
pub fn translate(
    ram: &mut [u32],
    cpu: &Cpu,
    va: u32,
    access: Access,
    mmio: bool,
) -> Result<Mapping, u32> {
    translate_tracking(ram, cpu, va, access, mmio, |_| {})
}

// Host translation misses may update the same PTEs as the VP walker.
pub fn translate_tracking(
    ram: &mut [u32],
    cpu: &Cpu,
    va: u32,
    access: Access,
    mmio: bool,
    changed: impl FnOnce(usize),
) -> Result<Mapping, u32> {
    let access_fault = match access {
        Access::Fetch => 1u32,
        Access::Load => 5,
        Access::Store => 7,
    };
    let page_fault = match access {
        Access::Fetch => 12u32,
        Access::Load => 13,
        Access::Store => 15,
    };
    let bytes = core::mem::size_of_val(ram);
    let valid = |pa: usize| {
        pa < bytes || (mmio && access != Access::Fetch && cpu.config.mmio(pa).is_some())
    };
    if cpu.satp & MODE == 0 {
        let pa = va as usize;
        if !valid(pa) {
            return Err(access_fault);
        }
        return Ok(Mapping { pa, writable: true });
    }
    let mut table = ((cpu.satp & 0x3f_ffff) as usize) << 12;
    for shift in [22, 12] {
        let vpn = (va >> shift) & 1023;
        let pte = ram.get_mut(table / 4 + vpn as usize).ok_or(access_fault)?;
        let bits = *pte;
        if bits & V == 0 || (bits & W != 0 && bits & R == 0) {
            return Err(page_fault);
        }
        let base = ((bits >> 10) as usize) << 12;
        if bits & (R | X) == 0 {
            if bits & (D | A | U) != 0 {
                return Err(page_fault);
            }
            table = base;
            continue;
        }
        let required = match access {
            Access::Fetch => X,
            Access::Load if cpu.sstatus & MXR != 0 => R | X,
            Access::Load => R,
            Access::Store => W,
        };
        let allowed = if cpu.user != 0 {
            bits & U != 0
        } else {
            bits & U == 0 || (access != Access::Fetch && cpu.sstatus & SUM != 0)
        };
        let mask = (1usize << shift) - 1;
        if !allowed || bits & required == 0 || base & mask != 0 {
            return Err(page_fault);
        }
        let pa = base | (va as usize & mask);
        if !valid(pa) {
            return Err(access_fault);
        }
        // No other hart or DMA can modify a PTE during this walk.
        let updated = bits | A | if access == Access::Store { D } else { 0 };
        if updated != bits {
            *pte = updated;
            changed(table + vpn as usize * 4);
        }
        // A clean writable page traps once more on its first write.
        return Ok(Mapping {
            pa,
            writable: *pte & (W | D) == W | D,
        });
    }
    Err(page_fault)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::{PAGE, PLIC, PLIC_SIZE, VIRTIO};

    fn supervisor(satp: u32) -> Cpu {
        Cpu {
            satp,
            ..Cpu::default()
        }
    }

    #[test]
    fn host_fetch_marks_pte_only_on_change() {
        let cpu = supervisor(MODE);
        let mut ram = tables(R | X);
        let mut seen = Vec::new();
        for _ in 0..2 {
            translate_tracking(&mut ram, &cpu, 0, Access::Fetch, false, |at| seen.push(at))
                .unwrap();
        }
        assert_eq!(seen, [PAGE]);
        assert_ne!(ram[PAGE / 4] & A, 0);
    }

    #[test]
    fn bare_and_user_permissions() {
        let mut cpu = supervisor(0);
        let mut ram = tables(X | U);
        assert_eq!(walk(&mut ram, &cpu, 0, Access::Fetch).unwrap().pa, 0);
        assert_eq!(walk(&mut ram, &cpu, 0x3000, Access::Store), Err(7));
        cpu.satp = MODE;
        cpu.sstatus = SUM;
        assert_eq!(walk(&mut ram, &cpu, 0, Access::Load), Err(13));
        cpu.sstatus |= MXR;
        assert!(walk(&mut ram, &cpu, 0, Access::Load).is_ok());
        assert_eq!(walk(&mut ram, &cpu, 0, Access::Fetch), Err(12));
        cpu.user = 1;
        assert!(walk(&mut ram, &cpu, 0, Access::Fetch).is_ok());
        assert_eq!(walk(&mut tables(R | W), &cpu, 0, Access::Store), Err(15));
    }

    // Root at PA 0, leaf table at PA 0x1000, mapped page at PA 0x2000.
    const LEAF: usize = PAGE / 4;
    fn tables(flags: u32) -> Vec<u32> {
        let mut ram = vec![0; 3 * PAGE / 4];
        ram[0] = (1 << 10) | V;
        ram[LEAF] = (2 << 10) | V | flags;
        ram
    }

    #[test]
    fn first_read_then_write_sets_accessed_and_dirty() {
        let mut ram = tables(R | W);
        assert_eq!(
            walk(&mut ram, &supervisor(MODE), 0xabc, Access::Load),
            Ok(Mapping {
                pa: 0x2abc,
                writable: false
            })
        );
        assert_eq!(ram[LEAF] & (A | D), A);
        assert!(
            walk(&mut ram, &supervisor(MODE), 0xabc, Access::Store)
                .unwrap()
                .writable
        );
        assert_eq!(ram[LEAF] & (A | D), A | D);
    }

    #[test]
    fn permission_failures_leave_leaf_intact() {
        for (flags, access, cause) in [
            (X, Access::Load, 13),
            (R, Access::Store, 15),
            (R | W, Access::Fetch, 12),
            (W, Access::Store, 15),
            (R | U, Access::Load, 13),
            (X | U, Access::Fetch, 12),
        ] {
            let mut ram = tables(flags);
            let old = ram[LEAF];
            assert_eq!(walk(&mut ram, &supervisor(MODE), 0, access), Err(cause));
            assert_eq!(ram[LEAF], old);
        }
        assert!(walk(&mut tables(X), &supervisor(MODE), 0, Access::Fetch).is_ok());
    }

    #[test]
    fn invalid_table_and_out_of_bounds_physical_addresses() {
        let mut ram = tables(R);
        ram[0] |= A;
        assert_eq!(walk(&mut ram, &supervisor(MODE), 0, Access::Load), Err(13));
        assert_eq!(
            walk(&mut ram, &supervisor(MODE | 0x3f_ffff), 0, Access::Fetch),
            Err(1)
        );
        ram[0] = 0xffff_fc01;
        assert_eq!(walk(&mut ram, &supervisor(MODE), 0, Access::Store), Err(7));
        ram[0] = 0xffff_fc03;
        assert_eq!(walk(&mut ram, &supervisor(MODE), 0, Access::Load), Err(13)); // unaligned megapage
        ram[0] = (1 << 10) | V;
        ram[LEAF] = 0xffff_fc03;
        assert_eq!(walk(&mut ram, &supervisor(MODE), 0, Access::Load), Err(5));
    }

    #[test]
    fn mmio_requires_disk_word_data_access_and_full_physical_address() {
        let mut cpu = supervisor(0);
        let mut ram = tables(R | W);
        assert_eq!(
            translate(&mut ram, &cpu, VIRTIO, Access::Load, true),
            Err(5)
        );
        cpu.config = crate::abi::Rv32Config::sbi(cpu.config.ram_bytes, false);
        for pa in [PLIC, VIRTIO] {
            assert_eq!(translate(&mut ram, &cpu, pa, Access::Load, true), Err(5));
        }
        cpu.config = crate::abi::Rv32Config::sbi(cpu.config.ram_bytes, true);
        for pa in [PLIC, PLIC + PLIC_SIZE - 4, VIRTIO, VIRTIO + PAGE as u32 - 4] {
            assert_eq!(
                translate(&mut ram, &cpu, pa, Access::Load, true)
                    .unwrap()
                    .pa,
                pa as usize
            );
            assert_eq!(translate(&mut ram, &cpu, pa, Access::Fetch, true), Err(1));
            assert_eq!(walk(&mut ram, &cpu, pa, Access::Store), Err(7));
        }
        for pa in [PLIC - 4, PLIC + PLIC_SIZE, VIRTIO + PAGE as u32, VIRTIO + 1] {
            assert_eq!(translate(&mut ram, &cpu, pa, Access::Store, true), Err(7));
        }
        cpu.satp = MODE;
        // A valid physical address one 4 GiB window above virtio must not
        // alias the MMIO device when the 34-bit PPN product is narrowed.
        ram[LEAF] = (VIRTIO >> 2) | (1 << 30) | V | R | W;
        assert_eq!(translate(&mut ram, &cpu, 0, Access::Load, true), Err(5));
        assert_eq!(ram[LEAF] & (A | D), 0);
        ram[LEAF] &= !(1 << 30);
        assert_eq!(
            translate(&mut ram, &cpu, 0, Access::Store, true)
                .unwrap()
                .pa,
            VIRTIO as usize
        );
        assert_eq!(ram[LEAF] & (A | D), A | D);
    }

    #[test]
    fn megapage_retains_the_low_22_address_bits() {
        let mut ram = vec![0u32; (4 << 20) / 4];
        ram[1023] = V | R;
        let mapping = walk(&mut ram, &supervisor(MODE), 0xffff_fffc, Access::Load).unwrap();
        assert_eq!(mapping.pa, 0x3f_fffc);
        assert_eq!(ram[1023], V | R | A);
    }
}
