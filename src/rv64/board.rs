//! Prepared RV64 direct boots and the RV64 adapter for the SBI services.
use super::*;
use crate::{
    devices::Console,
    sbi::{self, Event},
};
use sv39::{Config, System};
use vm_fdt::{FdtWriter, FdtWriterResult};

#[cfg(misa_host)]
pub(super) mod devices;
#[cfg(misa_host)]
pub(super) mod runner;
#[cfg(misa_host)]
pub use runner::run;
#[cfg(misa_host)]
pub(super) mod system;

const CONFIG: Config = Config::SBI;
const RESERVED: u64 = 2 << 20;
pub(super) const START: u64 = CONFIG.base + RESERVED;
pub(super) const DTB: u64 = CONFIG.base + CONFIG.bytes as u64 - RESERVED;
const TIMEBASE: u32 = 10_000_000;

// Only validated bytes and the initial hart state survive a reset.
pub(super) struct Boot<'a> {
    pub entry: u64,
    pub rvc: bool,
    pub sys: System,
    pub x: [u64; 32],
    pub dtb: Vec<u8>,
    segments: Vec<(usize, &'a [u8])>,
}

impl<'a> Boot<'a> {
    pub fn supervisor(bytes: &'a [u8]) -> Result<Self, String> {
        Self::prepare(bytes, None)
    }

    // Disk boots pass the guest's own root selection through /chosen.
    pub fn prepare(bytes: &'a [u8], bootargs: Option<&str>) -> Result<Self, String> {
        let h = elf::rv64_header(bytes)?;
        let mut segments = Vec::new();
        let entry = elf::physical_rv64(h, bytes, DTB as u32, |pa, _, _, data| {
            if pa < START {
                return Err(format!(
                    "RV64 segment below available SBI memory at {pa:#018x}"
                ));
            }
            segments.push(((pa - CONFIG.base) as usize, data));
            Ok(())
        })?;
        let rvc = h.e_flags(LittleEndian) & EF_RISCV_RVC != 0;
        let dtb = device_tree(rvc, bootargs).map_err(|e| format!("device tree: {e}"))?;
        if dtb.len() as u64 > RESERVED {
            return Err("device tree exceeds reserved space".into());
        }
        let mut x = [0; 32];
        x[11] = DTB;
        Ok(Self {
            entry,
            rvc,
            sys: System {
                config: Config {
                    disk: bootargs.is_some().into(),
                    ..CONFIG
                },
                deadline: u64::MAX,
                ..Default::default()
            },
            x,
            dtb,
            segments,
        })
    }

    pub fn install(&self, ram: &mut [u8]) {
        // New partitions have zeroed RAM, including every BSS and gap.
        let at = (DTB - CONFIG.base) as usize;
        ram[at..at + self.dtb.len()].copy_from_slice(&self.dtb);
        for &(start, data) in &self.segments {
            ram[start..start + data.len()].copy_from_slice(data);
        }
    }
}

fn device_tree(rvc: bool, bootargs: Option<&str>) -> FdtWriterResult<Vec<u8>> {
    let mut f = FdtWriter::new()?;
    let root = f.begin_node("")?;
    f.property_string("compatible", "misa,rv64")?;
    f.property_string("model", "Misa RV64")?;
    f.property_u32("#address-cells", 2)?;
    f.property_u32("#size-cells", 2)?;
    let mem = f.begin_node(&format!("memory@{:x}", CONFIG.base))?;
    f.property_string("device_type", "memory")?;
    f.property_array_u64("reg", &[CONFIG.base, CONFIG.bytes.into()])?;
    f.end_node(mem)?;
    let reserved = f.begin_node("reserved-memory")?;
    f.property_u32("#address-cells", 2)?;
    f.property_u32("#size-cells", 2)?;
    f.property_null("ranges")?;
    let firmware = f.begin_node(&format!("firmware@{:x}", CONFIG.base))?;
    f.property_array_u64("reg", &[CONFIG.base, RESERVED])?;
    f.property_null("no-map")?;
    f.end_node(firmware)?;
    f.end_node(reserved)?;
    let cpus = f.begin_node("cpus")?;
    f.property_u32("#address-cells", 1)?;
    f.property_u32("#size-cells", 0)?;
    f.property_u32("timebase-frequency", TIMEBASE)?;
    let hart = f.begin_node("cpu@0")?;
    f.property_string("device_type", "cpu")?;
    f.property_string("compatible", "riscv")?;
    f.property_string("status", "okay")?;
    f.property_u32("reg", 0)?;
    f.property_string("mmu-type", "riscv,sv39")?;
    let isa = if rvc {
        "rv64imafdc_zicsr_zifencei"
    } else {
        "rv64imafd_zicsr_zifencei"
    };
    f.property_string("riscv,isa", isa)?;
    f.property_string("riscv,isa-base", "rv64i")?;
    f.property_string_list(
        "riscv,isa-extensions",
        ["i", "m", "a", "f", "d", "c", "zicsr", "zifencei"]
            .into_iter()
            .filter(|&ext| ext != "c" || rvc)
            .map(String::from)
            .collect(),
    )?;
    let intc = f.begin_node("interrupt-controller")?;
    f.property_string("compatible", "riscv,cpu-intc")?;
    f.property_null("interrupt-controller")?;
    f.property_u32("#interrupt-cells", 1)?;
    f.property_phandle(1)?;
    f.end_node(intc)?;
    f.end_node(hart)?;
    f.end_node(cpus)?;
    let chosen = f.begin_node("chosen")?;
    f.property_string("stdout-path", "/soc/serial@10000000")?;
    if let Some(args) = bootargs {
        f.property_string("bootargs", args)?;
    }
    f.end_node(chosen)?;
    let soc = f.begin_node("soc")?;
    f.property_string("compatible", "simple-bus")?;
    f.property_u32("#address-cells", 2)?;
    f.property_u32("#size-cells", 2)?;
    f.property_null("ranges")?;
    let plic = f.begin_node("plic@c000000")?;
    f.property_string_list(
        "compatible",
        vec!["sifive,plic-1.0.0".into(), "riscv,plic0".into()],
    )?;
    f.property_array_u64("reg", &[sv39::PLIC_BASE, sv39::PLIC_BYTES])?;
    f.property_u32("#address-cells", 0)?;
    f.property_u32("#interrupt-cells", 1)?;
    f.property_null("interrupt-controller")?;
    // Context 0 belongs to firmware, context 1 to S-mode.
    f.property_array_u32("interrupts-extended", &[1, u32::MAX, 1, 9])?;
    f.property_u32("riscv,ndev", 95)?;
    f.property_phandle(2)?;
    f.end_node(plic)?;
    let uart = f.begin_node("serial@10000000")?;
    f.property_string("compatible", "ns16550a")?;
    f.property_array_u64("reg", &[sv39::UART_BASE, 0x100])?;
    f.property_u32("clock-frequency", 3_686_400)?;
    f.property_u32("interrupt-parent", 2)?;
    f.property_u32("interrupts", sv39::UART_IRQ)?;
    f.end_node(uart)?;
    if bootargs.is_some() {
        let block = f.begin_node(&format!("virtio@{:x}", sv39::BLOCK_BASE))?;
        f.property_string("compatible", "virtio,mmio")?;
        f.property_array_u64("reg", &[sv39::BLOCK_BASE, PAGE as u64])?;
        f.property_u32("interrupt-parent", 2)?;
        f.property_u32("interrupts", sv39::BLOCK_IRQ)?;
        f.end_node(block)?;
    }
    f.end_node(soc)?;
    f.end_node(root)?;
    f.finish()
}

pub(super) fn call(args: &mut [u64; 8], ram: &mut [u8], console: &mut Console) -> Option<Event> {
    const HSM: u64 = 0x48534d;
    let [a0, a1, _, _, _, _, fid, eid] = *args;
    const ALREADY_AVAILABLE: u64 = -6i64 as u64;
    let invalid = sbi::INVALID_PARAM as u64;
    console.output.clear();
    let (error, value) = match (eid, fid) {
        // Legacy calls ignore a6 and preserve a1.
        (1, _) => {
            console.output.push(a0 as u8);
            args[0] = 0;
            return Some(Event::Console);
        }
        (0x10, 3) if matches!(a0, 1 | HSM | sv39::IPI | sv39::RFENCE) => (0, 1),
        (HSM, 2) => (if a0 == 0 { 0 } else { invalid }, 0), // hart 0 is STARTED
        (HSM, 0) => (if a0 == 0 { ALREADY_AVAILABLE } else { invalid }, 0),
        (sv39::IPI, 0) | (sv39::RFENCE, 0..=2) => (
            if sv39::hart_selected(a0, a1).is_some() {
                0
            } else {
                invalid
            },
            0,
        ),
        _ => return sbi::call(args, CONFIG.base, ram, console, |_| {}),
    };
    args[0] = error;
    args[1] = value;
    None
}
