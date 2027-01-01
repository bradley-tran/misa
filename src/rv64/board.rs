//! Prepared RV64 direct boots and the RV64 adapter for the SBI services.
use super::*;
use crate::{
    devices::Console,
    sbi::{self, Event},
};
use sv39::{Config, System};
use vm_fdt::{FdtWriter, FdtWriterResult};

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
        let h = elf::rv64_header(bytes)?;
        let mut segments = Vec::new();
        elf::load_segments(h, bytes, Some(DTB as u32), |pa, _, _, data| {
            if pa < START {
                return Err(format!(
                    "RV64 segment below available SBI memory at {pa:#018x}"
                ));
            }
            segments.push(((pa - CONFIG.base) as usize, data));
            Ok(())
        })?;
        let rvc = h.e_flags(LittleEndian) & EF_RISCV_RVC != 0;
        let dtb = device_tree(rvc).map_err(|e| format!("device tree: {e}"))?;
        if dtb.len() as u64 > RESERVED {
            return Err("device tree exceeds reserved space".into());
        }
        let mut x = [0; 32];
        x[11] = DTB;
        Ok(Self {
            entry: h.e_entry(LittleEndian),
            rvc,
            sys: System {
                config: CONFIG,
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

fn device_tree(rvc: bool) -> FdtWriterResult<Vec<u8>> {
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
    f.end_node(root)?;
    f.finish()
}

pub(super) fn call(args: &mut [u64; 8], ram: &mut [u8], console: &mut Console) -> Option<Event> {
    sbi::call(args, CONFIG.base, ram, console, |_| {})
}
