//! Static RV32 ELF loading. Fixed guests use virtual pages, while supervisor
//! guests start with an identity-linked physical image and no page tables.
use crate::{
    abi::*,
    sv32::{MODE, R, V, W, X},
};
use object::{
    LittleEndian as LE,
    elf::*,
    read::elf::{FileHeader, ProgramHeader},
};
use std::collections::BTreeMap;

const SP: u32 = 0x8000_0000;
const STACK: u32 = 64 << 10;
const MASK: u32 = PAGE as u32 - 1;

#[derive(Clone)]
pub struct Page {
    pub flags: u32,
    pub bytes: Box<[u8; PAGE]>,
}

#[derive(Clone)]
pub struct Image {
    pub entry: u32,
    pub supervisor: bool,
    // Keyed by the page-aligned load address.
    pub pages: BTreeMap<u32, Page>,
}

impl Image {
    pub fn load(bytes: &[u8]) -> Result<Self, String> {
        Self::parse(bytes, false)
    }

    pub fn load_supervisor(bytes: &[u8]) -> Result<Self, String> {
        Self::parse(bytes, true)
    }

    fn parse(bytes: &[u8], supervisor: bool) -> Result<Self, String> {
        let header = FileHeader32::<LE>::parse(bytes).map_err(|e| e.to_string())?;
        if !header.is_little_endian()
            || header.e_machine(LE) != EM_RISCV
            || header.e_type(LE) != ET_EXEC
            || header.e_flags(LE) != 0
            || header.e_version(LE) != EV_CURRENT as u32
            || header.e_ehsize(LE) as usize != size_of::<FileHeader32<LE>>()
        {
            return Err("expected a little-endian RV32IMA static executable (ELF32, ILP32)".into());
        }
        let entry = header.e_entry(LE);
        let mut image = if supervisor {
            Self::bare(entry)
        } else {
            Self::new(entry)
        };
        let mut ranges = BTreeMap::new();
        let mut executable_entry = false;
        for ph in header
            .program_headers(LE, bytes)
            .map_err(|e| e.to_string())?
        {
            match ph.p_type(LE) {
                PT_INTERP | PT_DYNAMIC | PT_TLS => {
                    return Err("dynamic loading and TLS are unsupported".into());
                }
                PT_GNU_STACK if ph.p_flags(LE) & PF_X != 0 => {
                    return Err("executable stacks are unsupported".into());
                }
                PT_LOAD => {}
                _ => continue,
            }
            let va = ph.p_vaddr(LE);
            let size = ph.p_memsz(LE);
            let align = ph.p_align(LE);
            let offset = ph.p_offset(LE);
            if ph.p_filesz(LE) > size
                || (align > 1 && (!align.is_power_of_two() || va % align != offset % align))
                || (!supervisor && va & MASK != offset & MASK)
            {
                return Err(format!("invalid segment size or alignment at {va:#010x}"));
            }
            let data = ph
                .data(LE, bytes)
                .map_err(|_| format!("segment at {va:#010x} exceeds file"))?;
            if size == 0 {
                continue;
            }
            let flags = match ph.p_flags(LE) {
                PF_X => X,
                PF_R => R,
                f if f == PF_R | PF_X => R | X,
                f if f == PF_R | PF_W => R | W,
                f if supervisor && f == PF_R | PF_W | PF_X => R | W | X,
                _ => return Err(format!("unsupported segment permissions at {va:#010x}")),
            };
            if supervisor {
                let end = va as u64 + size as u64;
                if ph.p_paddr(LE) != va || end > RAM_SIZE as u64 {
                    return Err(format!(
                        "expected identity-linked segment inside RAM at {va:#010x}"
                    ));
                }
                // In Bare mode disjoint segments may share a physical page.
                if ranges
                    .range(..end)
                    .next_back()
                    .is_some_and(|(_, &limit)| limit > va as u64)
                {
                    return Err(format!("overlapping physical segment at {va:#010x}"));
                }
                ranges.insert(va as u64, end);
            }
            image.segment(va, size, flags, data)?;
            if flags & X != 0
                && image.entry >= va
                && (image.entry - va) as u64 + 4 <= data.len() as u64
            {
                executable_entry = true;
            }
        }
        if !executable_entry || image.entry & 3 != 0 {
            return Err(format!(
                "invalid executable entry point {:#010x}",
                image.entry
            ));
        }
        Ok(image)
    }

    pub(crate) fn new(entry: u32) -> Self {
        let mut pages = BTreeMap::new();
        for va in (SP - STACK..SP).step_by(PAGE) {
            pages.insert(
                va,
                Page {
                    flags: R | W,
                    bytes: Box::new([0; PAGE]),
                },
            );
        }
        Self {
            entry,
            pages,
            supervisor: false,
        }
    }

    pub(crate) fn bare(entry: u32) -> Self {
        Self {
            entry,
            pages: BTreeMap::new(),
            supervisor: true,
        }
    }

    pub(crate) fn segment(
        &mut self,
        va: u32,
        size: u32,
        flags: u32,
        data: &[u8],
    ) -> Result<(), String> {
        let end = va as u64 + size as u64;
        if end > 1 << 32 || data.len() > size as usize {
            return Err(format!("segment exceeds RV32 address space at {va:#010x}"));
        }
        let first = va & !MASK;
        // Check capacity before allocating, even for sparse zero-fill segments.
        let count = (end - first as u64).div_ceil(PAGE as u64) as usize;
        let exceeds_ram = if self.supervisor {
            end > RAM_SIZE as u64
        } else {
            self.pages.len() + count + 1 > RAM_SIZE / PAGE
        };
        if exceeds_ram {
            return Err("ELF exceeds guest RAM".into());
        }
        let mut remaining = data;
        for i in 0..count {
            let base = first + (i * PAGE) as u32;
            if !self.supervisor
                && (base == SP - STACK - PAGE as u32 || self.pages.contains_key(&base))
            {
                return Err(format!("overlapping or reserved page at {base:#010x}"));
            }
            let offset = va.saturating_sub(base) as usize;
            let n = remaining.len().min(PAGE - offset);
            let page = self.pages.entry(base).or_insert_with(|| Page {
                flags,
                bytes: Box::new([0; PAGE]),
            });
            page.bytes[offset..offset + n].copy_from_slice(&remaining[..n]);
            remaining = &remaining[n..];
        }
        if self.supervisor {
            return Ok(());
        }
        let tables = self
            .pages
            .keys()
            .map(|va| va >> 22)
            .collect::<std::collections::BTreeSet<_>>();
        if 1 + self.pages.len() + tables.len() > RAM_SIZE / PAGE {
            return Err("ELF and page tables exceed guest RAM".into());
        }
        Ok(())
    }

    pub fn initial_cpu(&self) -> Cpu {
        let mut cpu = Cpu {
            pc: self.entry,
            blocks_left: BLOCK_LIMIT,
            ..Cpu::default()
        };
        if !self.supervisor {
            cpu.satp = MODE;
            cpu.x[2] = SP;
        }
        cpu
    }

    pub fn install(&self, ram: &mut [u32]) {
        ram.fill(0);
        if self.supervisor {
            let bytes = object::pod::bytes_of_slice_mut(ram);
            for (&pa, page) in &self.pages {
                bytes[pa as usize..pa as usize + PAGE].copy_from_slice(&page.bytes[..]);
            }
            return;
        }
        // Fixed images have a root at PA zero, packed pages, then leaf
        // tables. Writable pages cannot alias code or page tables.
        let mut table = self.pages.len() + 1;
        for (index, (&va, page)) in self.pages.iter().enumerate() {
            let root = (va >> 22) as usize;
            if ram[root] == 0 {
                ram[root] = (table as u32) << 10 | V;
                table += 1;
            }
            let leaf = (ram[root] >> 10) as usize * (PAGE / 4);
            ram[leaf + (va as usize >> 12 & 1023)] = ((index + 1) as u32) << 10 | V | page.flags;
            let start = (index + 1) * (PAGE / 4);
            for (word, &bytes) in ram[start..].iter_mut().zip(page.bytes.as_chunks::<4>().0) {
                *word = u32::from_le_bytes(bytes);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sv32::{Access, walk};

    const ELF: &[u8] = include_bytes!("../tests/fixtures/checksum.elf");
    const TEXT: usize = 52;
    const DATA: usize = TEXT + 32;

    fn changed(offset: usize, value: u32) -> Vec<u8> {
        let mut bytes = ELF.to_vec();
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        bytes
    }

    #[test]
    fn supervisor_identity_layout_and_bounds() {
        let image = Image::load_supervisor(ELF).unwrap();
        let cpu = image.initial_cpu();
        assert_eq!(
            (cpu.pc, cpu.satp, cpu.user, cpu.vector_set),
            (0x10000, 0, 0, 0)
        );
        assert_eq!(cpu.x, [0; 32]);
        let mut ram = vec![u32::MAX; RAM_SIZE / 4];
        image.install(&mut ram);
        assert_eq!(ram[0], 0);
        assert_eq!(ram[0x12000 / 4], 0x0302_0100);
        assert_eq!(ram[0x12100 / 4], 0);
        assert_eq!(ram[RAM_SIZE / 4 - 1], 0);
        for (offset, value) in [
            (24, 0x10002),
            (24, 0x12000),
            (DATA + 12, 0),
            (TEXT + 24, PF_R),
            (DATA + 20, RAM_SIZE as u32),
        ] {
            assert!(Image::load_supervisor(&changed(offset, value)).is_err());
        }
        for (address, ok) in [(0x11000u32, false), (0x1102c, true), (0x400000, false)] {
            let mut bytes = changed(DATA + 28, 1);
            for offset in [DATA + 8, DATA + 12] {
                bytes[offset..offset + 4].copy_from_slice(&address.to_le_bytes());
            }
            assert_eq!(Image::load_supervisor(&bytes).is_ok(), ok);
        }
    }

    #[test]
    fn malformed_headers_and_segments() {
        for len in [0, 51, 52, 100, 0x1000, 0x3000] {
            assert!(Image::load(&ELF[..len]).is_err(), "length {len}");
        }
        let mut executable_stack = changed(DATA, PT_GNU_STACK);
        executable_stack[DATA + 24] |= PF_X as u8;
        assert!(Image::load(&executable_stack).is_err());
        for (offset, value) in [
            (0, 0),
            (4, 0x10102),
            (4, 0x10201), // magic, ELF64, big-endian
            (16, 0x00f3_0003),
            (16, 0x003e_0002), // ET_DYN, x86_64
            (20, 2),
            (24, 0x10002),
            (24, 0x12000),
            (24, 0x14000),
            (28, 0xffff_ffff),
            (36, 1),
            (36, 4),
            (36, 8),
            (40, 0),
            (DATA, PT_DYNAMIC),
            (DATA, PT_INTERP),
            (DATA, PT_TLS),
            (DATA + 4, 0xffff_f000), // out-of-file
            (DATA + 8, 0x10000),     // segment overlap
            (DATA + 8, 0x12001),
            (DATA + 28, 3), // alignment
            (DATA + 8, SP - STACK),
            (DATA + 8, SP - STACK - PAGE as u32),
            (DATA + 20, 1),
            (DATA + 20, RAM_SIZE as u32), // filesz > memsz, too large
            (TEXT + 8, 0xffff_f000),      // virtual address overflow
            (TEXT + 24, PF_R),
            (TEXT + 24, PF_W),
            (TEXT + 24, PF_R | PF_W | PF_X),
        ] {
            assert!(
                Image::load(&changed(offset, value)).is_err(),
                "offset {offset}, value {value:#x}"
            );
        }
    }

    #[test]
    fn installed_image_has_permissions_zero_fill_and_guard() {
        let image = Image::load(&changed(TEXT + 24, PF_X)).unwrap();
        let cpu = image.initial_cpu();
        assert_eq!((cpu.pc, cpu.x[2]), (0x10000, SP));
        assert_eq!(cpu.x.iter().filter(|&&v| v != 0).count(), 1);
        let mut ram = vec![u32::MAX; RAM_SIZE / 4];
        image.install(&mut ram);
        let text = walk(&mut ram, &cpu, cpu.pc, Access::Fetch).unwrap();
        assert_eq!(
            ram[text.pa / 4],
            u32::from_le_bytes(ELF[0x1000..0x1004].try_into().unwrap())
        );
        assert_eq!(walk(&mut ram, &cpu, cpu.pc, Access::Load), Err(13));
        assert_eq!(walk(&mut ram, &cpu, cpu.pc, Access::Store), Err(15));
        assert_eq!(walk(&mut ram, &cpu, 0x12000, Access::Fetch), Err(12));
        let data = walk(&mut ram, &cpu, 0x12000, Access::Store).unwrap();
        assert_eq!(ram[data.pa / 4], 0x0302_0100);
        assert_eq!(ram[(data.pa + 256) / 4], 0);
        for va in [SP - STACK, SP - 4] {
            assert!(walk(&mut ram, &cpu, va, Access::Store).is_ok());
            assert_eq!(walk(&mut ram, &cpu, va, Access::Fetch), Err(12));
        }
        assert_eq!(walk(&mut ram, &cpu, SP - STACK - 4, Access::Store), Err(15));
    }

    #[test]
    fn unaligned_segment_spans_pages_and_tables_count_toward_ram() {
        let mut image = Image::new(0);
        image.segment(0x3f_fffe, 7, R, &[1, 2, 3, 4]).unwrap();
        assert_eq!(&image.pages[&0x3f_f000].bytes[4094..], &[1, 2]);
        assert_eq!(&image.pages[&0x40_0000].bytes[..5], &[3, 4, 0, 0, 0]);
        // This would fit without the leaf tables.
        let remaining = RAM_SIZE - PAGE * (image.pages.len() + 1);
        assert!(
            image
                .segment(0x1000_0000, remaining as u32, R, &[])
                .is_err()
        );
    }
}
