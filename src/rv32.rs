//! Single-hart RV32 SBI board and prepared direct-boot images.
use crate::{abi::*, elf};
use vm_fdt::{FdtWriter, FdtWriterResult};

#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
pub mod plic;
pub mod sbi;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
pub mod supervisor;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
pub mod system;

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Console,
    TimerSet(u64),
    TimerEnabled,
    Budget,
    Shutdown,
    Reboot,
    SystemFailure,
}

const DTB_SPACE: u32 = 2 << 20;
pub const DEFAULT_MIB: u32 = 128;

pub fn board(mib: u32, disk: bool) -> Result<Rv32Config, String> {
    if !(64..=512).contains(&mib) || !mib.is_multiple_of(4) {
        return Err("RV32 SBI RAM must be 64..512 MiB in 4 MiB increments".into());
    }
    Ok(Rv32Config::sbi(mib << 20, disk))
}

impl Rv32Config {
    pub fn dtb_pa(self) -> u32 {
        self.ram_bytes - DTB_SPACE
    }
}

/// Loaders validate all physical extents, including zero-fill, before reset.
/// Only immutable image bytes and initial register values survive a reboot.
pub struct Boot<'a> {
    pub cpu: Cpu,
    pub dtb: Vec<u8>,
    segments: Vec<(u32, &'a [u8])>,
}

impl<'a> Boot<'a> {
    pub fn supervisor(bytes: &'a [u8]) -> Result<Self, String> {
        let config = board(DEFAULT_MIB, false)?;
        let mut segments = Vec::new();
        let entry = elf::physical_rv32(bytes, config.dtb_pa(), |pa, data| {
            segments.push((pa, data));
        })?;
        Self::new(config, entry, segments, None, 0)
    }

    pub fn new(
        config: Rv32Config,
        entry: u32,
        segments: Vec<(u32, &'a [u8])>,
        bootargs: Option<&str>,
        reserve_low: u32,
    ) -> Result<Self, String> {
        let dtb =
            device_tree(config, bootargs, reserve_low).map_err(|e| format!("device tree: {e}"))?;
        if dtb.len() > DTB_SPACE as usize {
            return Err("device tree exceeds reserved space".into());
        }
        let mut cpu = Cpu {
            config,
            pc: entry,
            deadline: u64::MAX,
            blocks_left: BLOCK_LIMIT,
            ..Cpu::default()
        };
        cpu.x[11] = config.dtb_pa();
        Ok(Self { cpu, dtb, segments })
    }

    pub fn install(&self, ram: &mut [u8]) {
        // WHP backing is freshly zeroed, including BSS and gaps.
        let at = self.cpu.config.dtb_pa() as usize;
        ram[at..at + self.dtb.len()].copy_from_slice(&self.dtb);
        for &(pa, data) in &self.segments {
            ram[pa as usize..][..data.len()].copy_from_slice(data);
        }
    }
}

fn device_tree(
    config: Rv32Config,
    bootargs: Option<&str>,
    reserve_low: u32,
) -> FdtWriterResult<Vec<u8>> {
    let mut f = FdtWriter::new()?;
    let root = f.begin_node("")?;
    f.property_string("compatible", "misa,rv32")?;
    f.property_string("model", "Misa RV32")?;
    f.property_u32("#address-cells", 1)?;
    f.property_u32("#size-cells", 1)?;
    if let Some(args) = bootargs {
        let chosen = f.begin_node("chosen")?;
        f.property_string("bootargs", args)?;
        f.end_node(chosen)?;
    }
    let mem = f.begin_node("memory@0")?;
    f.property_string("device_type", "memory")?;
    f.property_array_u32("reg", &[0, config.ram_bytes])?;
    f.end_node(mem)?;
    if reserve_low != 0 {
        let reserved = f.begin_node("reserved-memory")?;
        f.property_u32("#address-cells", 1)?;
        f.property_u32("#size-cells", 1)?;
        f.property_null("ranges")?;
        let low = f.begin_node("reserved@0")?;
        f.property_array_u32("reg", &[0, reserve_low])?;
        f.property_null("no-map")?;
        f.end_node(low)?;
        f.end_node(reserved)?;
    }
    let cpus = f.begin_node("cpus")?;
    f.property_u32("#address-cells", 1)?;
    f.property_u32("#size-cells", 0)?;
    f.property_u32("timebase-frequency", Rv32Config::TIMEBASE)?;
    let hart = f.begin_node("cpu@0")?;
    f.property_string("device_type", "cpu")?;
    f.property_string("compatible", "riscv")?;
    f.property_u32("reg", 0)?;
    f.property_string("mmu-type", "riscv,sv32")?;
    f.property_string("riscv,isa-base", "rv32i")?;
    f.property_string_list(
        "riscv,isa-extensions",
        ["i", "m", "a", "zicsr", "zifencei"]
            .map(String::from)
            .into(),
    )?;
    let intc = f.begin_node("interrupt-controller")?;
    f.property_string("compatible", "riscv,cpu-intc")?;
    f.property_null("interrupt-controller")?;
    f.property_u32("#interrupt-cells", 1)?;
    f.property_phandle(1)?;
    f.end_node(intc)?;
    f.end_node(hart)?;
    f.end_node(cpus)?;
    if config.has_disk() {
        let plic = f.begin_node(&format!("interrupt-controller@{PLIC:x}"))?;
        f.property_string("compatible", "sifive,plic-1.0.0")?;
        f.property_array_u32("reg", &[PLIC, PLIC_SIZE])?;
        f.property_null("interrupt-controller")?;
        f.property_u32("#address-cells", 0)?;
        f.property_u32("#interrupt-cells", 1)?;
        f.property_u32("riscv,ndev", Rv32Config::BLOCK_IRQ)?;
        f.property_array_u32("interrupts-extended", &[1, Rv32Config::EXTERNAL_IRQ])?;
        f.property_phandle(2)?;
        f.end_node(plic)?;
        let block = f.begin_node(&format!("virtio@{VIRTIO:x}"))?;
        f.property_string("compatible", "virtio,mmio")?;
        f.property_array_u32("reg", &[VIRTIO, PAGE as u32])?;
        f.property_u32("interrupt-parent", 2)?;
        f.property_u32("interrupts", Rv32Config::BLOCK_IRQ)?;
        f.property_null("dma-coherent")?;
        f.end_node(block)?;
    }
    f.end_node(root)?;
    f.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ELF: &[u8] = include_bytes!("../tests/fixtures/rv32-sbi.elf");

    #[test]
    fn supervisor_has_a_diskless_board_tree_and_no_os_boot_policy() {
        let image = Boot::supervisor(ELF).unwrap();
        let c = image.cpu;
        assert_eq!(
            (c.pc, c.user, c.satp, c.sstatus, c.sie),
            (0x10000, 0, 0, 0, 0)
        );
        assert_eq!(
            (c.time, c.deadline, c.blocks_left),
            (0, u64::MAX, BLOCK_LIMIT)
        );
        assert_eq!(c.config, Rv32Config::sbi(128 << 20, false));
        let mut registers = [0; 32];
        registers[11] = 0x07e0_0000;
        assert_eq!(c.x, registers);
        let contains = |bytes: &[u8]| image.dtb.windows(bytes.len()).any(|w| w == bytes);
        for bytes in [
            b"misa,rv32\0".as_slice(),
            b"riscv,sv32\0",
            b"riscv,cpu-intc\0",
            &10_000_000u32.to_be_bytes(),
            &(128u64 << 20).to_be_bytes(),
        ] {
            assert!(contains(bytes));
        }
        for bytes in [
            b"bootargs\0".as_slice(),
            b"reserved-memory\0",
            b"virtio,mmio\0",
            b"sifive,plic-1.0.0\0",
        ] {
            assert!(!contains(bytes));
        }
    }

    #[test]
    fn physical_segments_respect_bss_and_dtb_boundaries() {
        // The fixture has a file-backed code segment and one page of BSS.
        const DATA: usize = 52 + 32;
        const DTB: u32 = 0x07e0_0000;
        let with_bss = |address: u32, size: u32| {
            let mut elf = ELF.to_vec();
            for (offset, value) in [(8, address), (12, address), (20, size)] {
                elf[DATA + offset..DATA + offset + 4].copy_from_slice(&value.to_le_bytes());
            }
            elf
        };
        let last = with_bss(DTB - 4096, 4096);
        assert!(Boot::supervisor(&last).is_ok());
        assert!(elf::Image::load_supervisor(&last).is_err());
        for bad in [
            with_bss(DTB - 4096, 4097),
            with_bss(DTB, 4096),
            with_bss(0x10000, 4096),
            with_bss(0xffff_f000, 8192),
        ] {
            assert!(Boot::supervisor(&bad).is_err());
        }
        assert!(Boot::supervisor(&ELF[..64]).is_err());
        assert!(Boot::supervisor(include_bytes!("../tests/fixtures/arm-supervisor.elf")).is_err());
    }
}
