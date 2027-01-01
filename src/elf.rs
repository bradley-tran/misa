//! Static ELF validation and loading for RISC-V and ARM guests.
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

fn header<H: FileHeader<Endian = LE>>(bytes: &[u8]) -> Result<&H, String> {
    let header = H::parse(bytes).map_err(|e| e.to_string())?;
    if !header.is_little_endian()
        || header.e_type(LE) != ET_EXEC
        || header.e_version(LE) != EV_CURRENT as u32
        || header.e_ehsize(LE) as usize != size_of::<H>()
    {
        return Err("expected a static little-endian ELF executable".into());
    }
    Ok(header)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    Rv32,
    Arm,
    Rv64,
}

pub fn architecture(bytes: &[u8]) -> Result<Arch, String> {
    if bytes.get(4) == Some(&ELFCLASS64) {
        rv64_header(bytes)?;
        return Ok(Arch::Rv64);
    }
    match header::<FileHeader32<LE>>(bytes)?.e_machine(LE) {
        EM_ARM => Ok(Arch::Arm),
        EM_RISCV => Ok(Arch::Rv32),
        _ => Err("expected an ARM or RISC-V executable".into()),
    }
}

pub(crate) fn rv64_header(bytes: &[u8]) -> Result<&FileHeader64<LE>, String> {
    let h = header::<FileHeader64<LE>>(bytes)?;
    let flags = h.e_flags(LE);
    if h.e_machine(LE) != EM_RISCV
        || flags & !(EF_RISCV_RVC | EF_RISCV_FLOAT_ABI) != 0
        || flags & EF_RISCV_FLOAT_ABI == EF_RISCV_FLOAT_ABI_QUAD
    {
        return Err(
            "expected a little-endian RV64GC static executable (ELF64, LP64/LP64F/LP64D, optional RVC)"
                .into(),
        );
    }
    Ok(h)
}

pub(crate) fn load_segments<'a, H: FileHeader<Endian = LE>>(
    header: &H,
    bytes: &'a [u8],
    physical_limit: Option<u32>,
    install: impl FnMut(H::Word, H::Word, u32, &'a [u8]) -> Result<(), String>,
) -> Result<(), String> {
    segments(header, bytes, physical_limit, false, install).map(|_| ())
}

// Direct SBI boots may link the kernel at its eventual virtual address.
// Translate the entry as well as the payload, without modifying the ELF.
pub(crate) fn physical_rv64<'a>(
    header: &FileHeader64<LE>,
    bytes: &'a [u8],
    limit: u32,
    install: impl FnMut(u64, u64, u32, &'a [u8]) -> Result<(), String>,
) -> Result<u64, String> {
    segments(header, bytes, Some(limit), true, install)
}

fn segments<'a, H: FileHeader<Endian = LE>>(
    header: &H,
    bytes: &'a [u8],
    physical_limit: Option<u32>,
    physical_entry: bool,
    mut install: impl FnMut(H::Word, H::Word, u32, &'a [u8]) -> Result<(), String>,
) -> Result<u64, String> {
    let supervisor = physical_limit.is_some();
    let entry: u64 = header.e_entry(LE).into();
    let thumb = header.e_machine(LE) == EM_ARM && entry & 1 != 0;
    let pc = if thumb { entry & !1 } else { entry };
    let rvc = header.is_type_64() && header.e_flags(LE) & EF_RISCV_RVC != 0;
    let width = if thumb || rvc { 2 } else { 4 };
    let mut ranges = BTreeMap::new();
    let mut executable_entry = None;
    let mut needs_second = false;
    let mut executable_second = None;
    let mut virtual_ranges = BTreeMap::new();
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
        let va: u64 = ph.p_vaddr(LE).into();
        let size: u64 = ph.p_memsz(LE).into();
        let align: u64 = ph.p_align(LE).into();
        let offset: u64 = ph.p_offset(LE).into();
        if ph.p_filesz(LE).into() > size
            || (align > 1 && (!align.is_power_of_two() || va % align != offset % align))
            || (!supervisor && (va ^ offset) & u64::from(MASK) != 0)
        {
            return Err(format!("invalid segment size or alignment at {va:#010x}"));
        }
        let data = ph
            .data(LE, bytes)
            .map_err(|_| format!("segment at {va:#010x} exceeds file"))?;
        if size == 0 {
            continue;
        }
        let flags = ph.p_flags(LE);
        if ![PF_X, PF_R, PF_R | PF_X, PF_R | PF_W].contains(&flags)
            && !(supervisor && flags == PF_R | PF_W | PF_X)
        {
            return Err(format!("unsupported segment permissions at {va:#010x}"));
        }
        let address = if physical_entry {
            ph.p_paddr(LE)
        } else {
            ph.p_vaddr(LE)
        };
        let start = address.into();
        if let Some(limit) = physical_limit {
            let end = start.checked_add(size).ok_or("physical segment overflow")?;
            if physical_entry {
                let last = va.checked_add(size - 1).ok_or("virtual segment overflow")?;
                if (align > 1 && start % align != offset % align)
                    || end > u64::from(limit)
                    || virtual_ranges
                        .range(..=last)
                        .next_back()
                        .is_some_and(|(_, &prev)| prev >= va)
                {
                    return Err(format!(
                        "invalid RV64 load segment at VA {va:#x}, PA {start:#x}"
                    ));
                }
                virtual_ranges.insert(va, last);
            } else if ph.p_paddr(LE).into() != va || end > u64::from(limit) {
                return Err(format!(
                    "expected identity-linked segment inside RAM at {va:#010x}"
                ));
            }
            // In Bare mode disjoint segments may share a physical page.
            if ranges
                .range(..end)
                .next_back()
                .is_some_and(|(_, &limit)| limit > start)
            {
                return Err(format!("overlapping physical segment at {start:#010x}"));
            }
            ranges.insert(start, end);
        }
        install(address, ph.p_memsz(LE), flags, data)?;
        if flags & PF_X != 0 {
            let contains = |addr: u64| {
                addr.checked_sub(va)
                    .and_then(|offset| offset.checked_add(width))
                    .is_some_and(|end| end <= data.len() as u64)
            };
            if contains(pc) {
                executable_entry = Some(start + (pc - va));
                needs_second = rvc && data[(pc - va) as usize] & 3 == 3;
            }
            // The second halfword can live in a different executable segment,
            // even one that precedes the entry segment in the header table.
            let next = pc.wrapping_add(2);
            if rvc && contains(next) {
                executable_second = Some(start + (next - va));
            }
        }
    }
    executable_entry
        .filter(|&start| {
            (pc | start) & (width - 1) == 0
                && (!needs_second || executable_second == Some(start.wrapping_add(2)))
        })
        .ok_or_else(|| format!("invalid executable entry point {entry:#010x}"))
}

fn rv32_header(bytes: &[u8]) -> Result<&FileHeader32<LE>, String> {
    let header = header::<FileHeader32<LE>>(bytes)?;
    if header.e_machine(LE) != EM_RISCV || header.e_flags(LE) != 0 {
        return Err("expected a little-endian RV32IMA static executable (ELF32, ILP32)".into());
    }
    Ok(header)
}

/// Validate complete physical ranges, including BSS, before exposing an entry.
/// A fresh machine supplies zeroed RAM, so only file-backed bytes need copying.
pub fn physical_rv32<'a>(
    bytes: &'a [u8],
    limit: u32,
    mut segment: impl FnMut(u32, &'a [u8]),
) -> Result<u32, String> {
    let header = rv32_header(bytes)?;
    load_segments(header, bytes, Some(limit), |pa, _, _, data| {
        segment(pa, data);
        Ok(())
    })?;
    Ok(header.e_entry(LE))
}

pub const ARM_SP: u32 = RAM_SIZE as u32;
pub const ARM_GUARD: u32 = ARM_SP - STACK - PAGE as u32;

pub struct ArmImage {
    /// ELF code pointer and initial dispatch key. Bit zero selects Thumb.
    pub entry: u32,
    pub ram: Vec<u8>,
    pub permissions: [u8; FLAT_PAGES],
}

impl ArmImage {
    pub fn load(bytes: &[u8]) -> Result<Self, String> {
        Self::parse(bytes, false)
    }

    pub fn load_supervisor(bytes: &[u8]) -> Result<Self, String> {
        Self::parse(bytes, true)
    }

    fn parse(bytes: &[u8], supervisor: bool) -> Result<Self, String> {
        let header = header::<FileHeader32<LE>>(bytes)?;
        let flags = header.e_flags(LE);
        if header.e_machine(LE) != EM_ARM || flags & !EF_ARM_ABI_FLOAT_SOFT != EF_ARM_EABI_VER5 {
            return Err("expected an ARM EABI5 soft-float executable".into());
        }
        let mut image = Self {
            entry: header.e_entry(LE),
            ram: vec![0; RAM_SIZE],
            permissions: [0; FLAT_PAGES],
        };
        if supervisor {
            if image.entry & 3 != 0 {
                return Err("ARM supervisor entry must be word aligned in ARM state".into());
            }
            load_segments(header, bytes, Some(RAM_SIZE as u32), |va, _, _, data| {
                let start = va as usize;
                image.ram[start..start + data.len()].copy_from_slice(data);
                Ok(())
            })?;
            return Ok(image);
        }
        image.permissions[(ARM_SP - STACK) as usize / PAGE..].fill(FLAT_R | FLAT_W);
        load_segments(header, bytes, None, |va, size, flags, data| {
            let start = va as usize;
            if u64::from(va) + u64::from(size) > u64::from(ARM_GUARD) {
                return Err(format!(
                    "segment at {va:#010x} exceeds ARM RAM or overlaps stack or guard"
                ));
            }
            let end = start + size as usize;
            let pages = &mut image.permissions[start / PAGE..end.div_ceil(PAGE)];
            if pages.iter().any(|&p| p != 0) {
                return Err(format!("overlapping ARM segment at {va:#010x}"));
            }
            const {
                assert!(FLAT_R as u32 == PF_R && FLAT_W as u32 == PF_W && FLAT_X as u32 == PF_X);
            }
            pages.fill(flags as u8);
            image.ram[start..start + data.len()].copy_from_slice(data);
            Ok(())
        })?;
        Ok(image)
    }
}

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
        let header = rv32_header(bytes)?;
        let entry = header.e_entry(LE);
        let mut image = if supervisor {
            Self::bare(entry)
        } else {
            Self::new(entry)
        };
        load_segments(
            header,
            bytes,
            supervisor.then_some(RAM_SIZE as u32),
            |va, size, flags, data| {
                let mut pte = 0;
                for (flag, bit) in [(PF_R, R), (PF_W, W), (PF_X, X)] {
                    if flags & flag != 0 {
                        pte |= bit;
                    }
                }
                image.segment(va, size, pte, data)
            },
        )?;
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
    const ARM: &[u8] = include_bytes!("../tests/fixtures/arm-checksum.elf");

    #[test]
    fn arm_pages_stack_and_detection() {
        assert_eq!(architecture(ARM).unwrap(), Arch::Arm);
        assert_eq!(architecture(ELF).unwrap(), Arch::Rv32);
        assert!(Image::load(ARM).is_err());
        assert!(Image::load_supervisor(ARM).is_err());
        assert!(ArmImage::load(ELF).is_err());
        let image = ArmImage::load(ARM).unwrap();
        assert_eq!(image.entry, 0x10000);
        assert_eq!(image.ram.len(), RAM_SIZE);
        assert_eq!(image.ram[0x120ff], 255);
        assert_eq!(&image.ram[0x12100..0x12104], &[0; 4]);
        assert_eq!(image.permissions[0x10..0x12], [FLAT_R | FLAT_X; 2]);
        assert_eq!(image.permissions[0x12], FLAT_R | FLAT_W);
        let guard = ARM_GUARD as usize / PAGE;
        assert!(image.permissions[0x13..=guard].iter().all(|&p| p == 0));
        assert_eq!(image.permissions[guard + 1..], [FLAT_R | FLAT_W; 16]);
    }

    #[test]
    fn arm_supervisor_requires_physical_layout_and_arm_entry() {
        let elf = include_bytes!("../tests/fixtures/arm-supervisor.elf");
        let image = ArmImage::load_supervisor(elf).unwrap();
        assert_eq!(image.entry, 0x10000);
        assert_ne!(image.ram[3], 0);
        assert!(image.ram[0x14000..].iter().all(|&b| b == 0));
        assert!(ArmImage::load_supervisor(ELF).is_err());
        for (at, value) in [
            (24, 0x10001u32),
            (24, 0x10002),
            (24, 0x14000),
            (DATA + 12, 0),
            (DATA + 20, RAM_SIZE as u32),
            (DATA + 24, PF_R),
        ] {
            let mut bytes = elf.to_vec();
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
            assert!(
                ArmImage::load_supervisor(&bytes).is_err(),
                "{at} {value:#x}"
            );
        }
        let mut bytes = elf.to_vec();
        bytes[DATA + 24..DATA + 28].copy_from_slice(&7u32.to_le_bytes());
        assert!(ArmImage::load_supervisor(&bytes).is_ok());
        assert!(ArmImage::load(&bytes).is_err());
    }

    #[test]
    fn arm_entry_checks_the_untagged_instruction_in_file_data() {
        let mut bytes = ARM.to_vec();
        for entry in [0x10001u32, 0x10003, 0x11023] {
            bytes[24..28].copy_from_slice(&entry.to_le_bytes());
            assert_eq!(ArmImage::load(&bytes).unwrap().entry, entry);
        }
        // One byte of the final halfword is now in zero-filled memory.
        bytes[TEXT + 16..TEXT + 20].copy_from_slice(&0x1023u32.to_le_bytes());
        assert!(ArmImage::load(&bytes).is_err());
        for load in [Image::load, Image::load_supervisor] {
            assert!(load(&changed(24, 0x10001)).is_err());
        }
    }

    #[test]
    fn arm_rejects_bad_headers_segments_and_entry() {
        for len in [0, 51, 52, 112, 0x2000, 0x30ff] {
            assert!(ArmImage::load(&ARM[..len]).is_err());
        }
        for (offset, value) in [
            (0, 0),
            (4, 0x010102),
            (4, 0x010201),
            (16, 0x0028_0003),
            (24, 0x11025),
            (24, 0x10002),
            (24, 0x11024),
            (24, 0x12000),
            (36, EF_ARM_EABI_VER4),
            (36, EF_ARM_EABI_VER5 | EF_ARM_ABI_FLOAT_HARD),
            (36, EF_ARM_EABI_VER5 | EF_ARM_BE8),
            (TEXT + 24, PF_R | PF_W | PF_X),
            (DATA, PT_INTERP),
            (DATA, PT_DYNAMIC),
            (DATA, PT_TLS),
            (DATA + 8, 0x11000),
            (DATA + 8, ARM_GUARD),
            (DATA + 8, ARM_GUARD + PAGE as u32),
            (DATA + 8, ARM_SP),
            (DATA + 8, 0xffff_f000),
            (DATA + 20, 255),
            (DATA + 20, u32::MAX),
            (DATA + 28, 3),
            (DATA + 4, 0xffff_f000),
        ] {
            let mut bytes = ARM.to_vec();
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            assert!(
                ArmImage::load(&bytes).is_err(),
                "offset {offset}, value {value:#x}"
            );
        }
    }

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
