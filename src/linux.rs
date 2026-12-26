//! The single-hart SBI platform. Physical addresses are offsets in guest RAM.
use crate::abi::*;
use vm_fdt::{FdtWriter, FdtWriterResult};

#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod boot;
pub mod sbi;
mod session;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod terminal;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
pub use boot::run;

const ENTRY: u32 = 4 << 20;
const TIMEBASE: u32 = 10_000_000;
const DTB_SPACE: u32 = 2 << 20;

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Mode {
    Timer,
    Shell,
    Smoke,
}

pub struct Options<'a> {
    path: &'a str,
    mode: Mode,
    mib: u32,
    backends: &'static [Backend],
}

impl<'a> Options<'a> {
    pub fn parse(mut args: &[&'a str]) -> Result<Self, String> {
        let mut path = None;
        let mut mode = Mode::Timer;
        let mut mib = None;
        let mut selection = None;
        while !args.is_empty() {
            match args {
                ["--ram", size, rest @ ..] if mib.is_none() => {
                    mib = Some(size.parse().map_err(|_| "invalid RAM size in MiB")?);
                    args = rest;
                }
                ["--backend", name, rest @ ..] if selection.is_none() => {
                    selection = Some(crate::backends(name)?);
                    args = rest;
                }
                [flag @ ("--shell" | "--smoke"), rest @ ..] if mode == Mode::Timer => {
                    mode = if *flag == "--shell" {
                        Mode::Shell
                    } else {
                        Mode::Smoke
                    };
                    args = rest;
                }
                [image, rest @ ..] if path.is_none() && !image.starts_with("--") => {
                    path = Some(*image);
                    args = rest;
                }
                _ => return Err(format!("invalid or repeated Linux argument: {}", args[0])),
            }
        }
        let backends = selection.unwrap_or(&[Backend::Shadow]);
        if mode == Mode::Shell && backends.len() != 1 {
            return Err("--shell requires a single backend".into());
        }
        Ok(Self {
            path: path.ok_or("linux requires a kernel Image")?,
            mode,
            mib: mib.unwrap_or(128),
            backends,
        })
    }
}

pub struct Image<'a> {
    kernel: &'a [u8],
    dtb: Vec<u8>,
    cpu: Cpu,
}

impl<'a> Image<'a> {
    pub fn load(kernel: &'a [u8], mib: u32) -> Result<Self, String> {
        if !(64..=512).contains(&mib) || !mib.is_multiple_of(4) {
            return Err("Linux RAM must be 64..512 MiB in 4 MiB increments".into());
        }
        let bytes = mib << 20;
        let dtb_pa = bytes - DTB_SPACE;
        // RISC-V boot image header v0.2. The raw Image omits BSS, which
        // is included in image_size and must fit before the device tree.
        let h = kernel.get(..64).ok_or("truncated Linux Image header")?;
        let qword = |i: usize| u64::from_le_bytes(h[i..i + 8].try_into().unwrap());
        if &h[56..60] != b"RSC\x05"
            || h[32..36] != 2u32.to_le_bytes()
            || qword(8) != ENTRY as u64
            || qword(24) != 0
            || h[60..64] != [0; 4]
        {
            return Err(
                "expected a raw little-endian RV32 S-mode Linux Image (v0.2, no EFI)".into(),
            );
        }
        let size = qword(16);
        if size < kernel.len() as u64 || size > (dtb_pa - ENTRY) as u64 {
            return Err("invalid Linux Image size or overlap with device tree".into());
        }
        let dtb = device_tree(bytes).map_err(|e| format!("device tree: {e}"))?;
        if dtb.len() > DTB_SPACE as usize {
            return Err("device tree exceeds reserved space".into());
        }
        let mut cpu = Cpu {
            pc: ENTRY,
            linux_ram: bytes,
            deadline: u64::MAX,
            blocks_left: BLOCK_LIMIT,
            ..Cpu::default()
        };
        cpu.x[11] = dtb_pa;
        Ok(Self { kernel, dtb, cpu })
    }

    fn install(&self, ram: &mut [u8]) {
        // WHP backing is freshly zeroed, including the kernel BSS.
        let at = self.cpu.x[11] as usize;
        ram[at..at + self.dtb.len()].copy_from_slice(&self.dtb);
        ram[ENTRY as usize..][..self.kernel.len()].copy_from_slice(self.kernel);
    }
}

fn device_tree(bytes: u32) -> FdtWriterResult<Vec<u8>> {
    let mut f = FdtWriter::new()?;
    let root = f.begin_node("")?;
    f.property_string("compatible", "misa,rv32")?;
    f.property_string("model", "Misa RV32")?;
    f.property_u32("#address-cells", 1)?;
    f.property_u32("#size-cells", 1)?;
    let chosen = f.begin_node("chosen")?;
    f.property_string(
        "bootargs",
        "earlycon=sbi console=hvc0 loglevel=8 rdinit=/init",
    )?;
    f.end_node(chosen)?;
    let mem = f.begin_node("memory@0")?;
    f.property_string("device_type", "memory")?;
    f.property_array_u32("reg", &[0, bytes])?;
    f.end_node(mem)?;
    let reserved = f.begin_node("reserved-memory")?;
    f.property_u32("#address-cells", 1)?;
    f.property_u32("#size-cells", 1)?;
    f.property_null("ranges")?;
    let low = f.begin_node("reserved@0")?;
    f.property_array_u32("reg", &[0, ENTRY])?;
    f.property_null("no-map")?;
    f.end_node(low)?;
    f.end_node(reserved)?;
    let cpus = f.begin_node("cpus")?;
    f.property_u32("#address-cells", 1)?;
    f.property_u32("#size-cells", 0)?;
    f.property_u32("timebase-frequency", TIMEBASE)?;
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
    f.end_node(root)?;
    f.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kernel() -> [u8; 64] {
        let mut h = [0; 64];
        h[8..12].copy_from_slice(&ENTRY.to_le_bytes());
        h[16..20].copy_from_slice(&4096u32.to_le_bytes());
        h[32] = 2;
        h[56..60].copy_from_slice(b"RSC\x05");
        h
    }

    #[test]
    fn linux_modes_and_option_order() {
        let defaults = Options::parse(&["Image"]).unwrap();
        assert_eq!((defaults.mode, defaults.mib), (Mode::Timer, 128));
        assert_eq!(defaults.backends, &[Backend::Shadow]);
        for args in [
            ["Image", "--backend", "all", "--smoke", "--ram", "64"],
            ["--ram", "64", "--backend", "all", "--smoke", "Image"],
        ] {
            let options = Options::parse(&args).unwrap();
            assert_eq!(options.path, "Image");
            assert_eq!((options.mode, options.mib), (Mode::Smoke, 64));
            assert_eq!(options.backends, Backend::ALL);
        }
        assert_eq!(
            Options::parse(&["--shell", "Image"]).unwrap().mode,
            Mode::Shell
        );
        for args in [
            &["Image", "--shell", "--backend", "all"][..],
            &["Image", "--shell", "--smoke"],
            &["Image", "--ram"],
            &["Image", "--ram", "64", "--ram", "128"],
            &["Image", "--backend", "unknown"],
            &["Image", "--backend", "shadow", "--backend", "all"],
            &["Image", "--smoke", "--smoke"],
            &["Image", "Image"],
            &["--shell"],
            &[],
        ] {
            assert!(Options::parse(args).is_err());
        }
    }

    #[test]
    fn reject_wrong_image_type_size_and_layout() {
        let h = kernel();
        assert!(Image::load(&h[..63], 128).is_err());
        for index in [8, 24, 32, 56, 60] {
            let mut bad = h;
            bad[index] ^= 1;
            assert!(Image::load(&bad, 128).is_err());
        }
        for size in [0u64, 63, (58 << 20) + 1, u64::MAX] {
            let mut bad = h;
            bad[16..24].copy_from_slice(&size.to_le_bytes());
            assert!(Image::load(&bad, 64).is_err());
        }
        for mib in [0, 60, 65, 514, u32::MAX] {
            assert!(Image::load(&h, mib).is_err());
        }
    }

    #[test]
    fn boot_registers_and_device_tree_track_ram_size() {
        let h = kernel();
        for mib in [64, 128, 252, 512] {
            let image = Image::load(&h, mib).unwrap();
            let c = image.cpu;
            assert_eq!((c.pc, c.satp, c.user, c.x[10]), (0x0040_0000, 0, 0, 0));
            assert_eq!(c.x[11], (mib - 2) << 20);
            assert_eq!(c.ram_bytes(), (mib as usize) << 20);
            let tree = &image.dtb;
            assert_eq!(&tree[..4], &0xd00d_feedu32.to_be_bytes());
            assert_eq!(&tree[4..8], &(tree.len() as u32).to_be_bytes());
            for value in [
                b"riscv,cpu-intc\0".as_slice(),
                b"riscv,sv32\0",
                b"earlycon=sbi console=hvc0 loglevel=8 rdinit=/init\0",
                b"i\0m\0a\0zicsr\0zifencei\0",
                &10_000_000u32.to_be_bytes(),
                &((mib as u64) << 20).to_be_bytes(),
            ] {
                assert!(tree.windows(value.len()).any(|v| v == value));
            }
            if mib == 64 {
                let mut ram = vec![0; c.ram_bytes()];
                image.install(&mut ram);
                assert_eq!(&ram[c.pc as usize..][..64], &h);
                assert_eq!(ram[c.pc as usize + 64], 0);
                assert_eq!(&ram[c.x[11] as usize..][..tree.len()], tree);
            }
        }
    }
}
