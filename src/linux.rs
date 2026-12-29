//! The single-hart SBI platform, with optional PLIC and virtio block MMIO.
use crate::abi::*;
use vm_fdt::{FdtWriter, FdtWriterResult};

#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod boot;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
pub(crate) mod devices;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
pub(crate) mod disk;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
pub(crate) mod measure;
pub mod sbi;
pub(crate) mod session;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
pub(crate) mod terminal;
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
    Bench,
}

pub struct Options<'a> {
    path: &'a str,
    arm: bool,
    mode: Mode,
    mib: u32,
    disk: bool,
    quick: bool,
    compare_cache: bool,
    backends: &'static [Backend],
}

impl<'a> Options<'a> {
    pub fn parse(mut args: &[&'a str]) -> Result<Self, String> {
        let mut path = None;
        let mut arch = None;
        let mut mode = None;
        let mut ram_only = false;
        let mut quick = false;
        let mut compare_cache = false;
        let mut mib = None;
        let mut selection = None;
        while !args.is_empty() {
            match args {
                ["--arch", name @ ("rv32" | "arm"), rest @ ..] if arch.is_none() => {
                    arch = Some(*name);
                    args = rest;
                }
                ["--ram", size, rest @ ..] if mib.is_none() => {
                    mib = Some(size.parse().map_err(|_| "invalid RAM size in MiB")?);
                    args = rest;
                }
                ["--backend", name, rest @ ..] if selection.is_none() => {
                    selection = Some(crate::backends(name)?);
                    args = rest;
                }
                ["--ram-only", rest @ ..] if !ram_only => {
                    ram_only = true;
                    args = rest;
                }
                ["--quick", rest @ ..] if !quick => {
                    quick = true;
                    args = rest;
                }
                ["--compare-cache", rest @ ..] if !compare_cache => {
                    compare_cache = true;
                    args = rest;
                }
                [
                    flag @ ("--timer" | "--shell" | "--smoke" | "--bench"),
                    rest @ ..,
                ] if mode.is_none() => {
                    mode = Some(match *flag {
                        "--timer" => Mode::Timer,
                        "--shell" => Mode::Shell,
                        "--smoke" => Mode::Smoke,
                        _ => Mode::Bench,
                    });
                    args = rest;
                }
                [image, rest @ ..] if path.is_none() && !image.starts_with("--") => {
                    path = Some(*image);
                    args = rest;
                }
                _ => return Err(format!("invalid or repeated Linux argument: {}", args[0])),
            }
        }
        let mode = mode.unwrap_or(Mode::Shell);
        let arm = arch == Some("arm");
        if arm && (mib.unwrap_or(128) != 128 || (mode == Mode::Timer && ram_only)) {
            return Err("ARM Linux requires 128 MiB (--ram-only is for sessions)".into());
        }
        if arm
            && selection.is_some_and(|s| {
                s != Backend::ALL && !matches!(s, [Backend::Shadow | Backend::Tlb256])
            })
        {
            return Err("ARM Linux supports --backend shadow, tlb256 or all".into());
        }
        if compare_cache && mode != Mode::Bench {
            return Err("--compare-cache requires --bench".into());
        }
        if quick && mode != Mode::Bench {
            return Err("--quick requires --bench".into());
        }
        if mode == Mode::Bench
            && (ram_only
                || mib.unwrap_or(128) != 128
                || selection.is_some_and(|b| b != Backend::ALL))
        {
            return Err("--bench requires 128 MiB, all backends and no --ram-only flag".into());
        }
        let backends = selection.unwrap_or(if mode == Mode::Bench {
            &Backend::ALL
        } else {
            &[Backend::Shadow]
        });
        if mode == Mode::Shell && backends.len() != 1 {
            return Err("--shell requires a single backend".into());
        }
        Ok(Self {
            path: path.ok_or("linux requires a kernel Image")?,
            arm,
            mode,
            mib: mib.unwrap_or(128),
            disk: !ram_only && mode != Mode::Timer && !(arm && compare_cache),
            quick,
            compare_cache,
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
    pub fn load(kernel: &'a [u8], mib: u32, disk: bool) -> Result<Self, String> {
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
        let dtb = device_tree(bytes, disk).map_err(|e| format!("device tree: {e}"))?;
        if dtb.len() > DTB_SPACE as usize {
            return Err("device tree exceeds reserved space".into());
        }
        let mut cpu = Cpu {
            pc: ENTRY,
            linux_ram: bytes,
            devices: disk.into(),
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

fn device_tree(bytes: u32, disk: bool) -> FdtWriterResult<Vec<u8>> {
    let mut f = FdtWriter::new()?;
    let root = f.begin_node("")?;
    f.property_string("compatible", "misa,rv32")?;
    f.property_string("model", "Misa RV32")?;
    f.property_u32("#address-cells", 1)?;
    f.property_u32("#size-cells", 1)?;
    let chosen = f.begin_node("chosen")?;
    f.property_string(
        "bootargs",
        if disk {
            "earlycon=sbi console=hvc0 loglevel=8 root=/dev/vda rootfstype=ext2 rw rootwait init=/init"
        } else {
            "earlycon=sbi console=hvc0 loglevel=8 rdinit=/ram-init"
        },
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
    if disk {
        let plic = f.begin_node(&format!("interrupt-controller@{PLIC:x}"))?;
        f.property_string("compatible", "sifive,plic-1.0.0")?;
        f.property_array_u32("reg", &[PLIC, PLIC_SIZE])?;
        f.property_null("interrupt-controller")?;
        f.property_u32("#address-cells", 0)?;
        f.property_u32("#interrupt-cells", 1)?;
        f.property_u32("riscv,ndev", 1)?;
        f.property_array_u32("interrupts-extended", &[1, 9])?;
        f.property_phandle(2)?;
        f.end_node(plic)?;
        let block = f.begin_node(&format!("virtio@{VIRTIO:x}"))?;
        f.property_string("compatible", "virtio,mmio")?;
        f.property_array_u32("reg", &[VIRTIO, PAGE as u32])?;
        f.property_u32("interrupt-parent", 2)?;
        f.property_u32("interrupts", 1)?;
        f.property_null("dma-coherent")?;
        f.end_node(block)?;
    }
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
    fn arm_linux_options() {
        let opts = Options::parse(&["--arch", "arm", "--timer", "Image"]).unwrap();
        assert!(opts.arm && !opts.disk);
        assert_eq!(opts.backends, &[Backend::Shadow]);
        assert!(!Options::parse(&["Image", "--arch", "rv32"]).unwrap().arm);
        assert!(
            Options::parse(&[
                "Image",
                "--arch",
                "arm",
                "--timer",
                "--backend",
                "all",
                "--ram",
                "128"
            ])
            .is_ok()
        );
        for flags in [
            &[][..],
            &["--shell"],
            &["--ram-only", "--backend", "tlb256"],
            &["--smoke", "--backend", "all"],
            &["--smoke", "--ram-only"],
        ] {
            let mut args = vec!["Image", "--arch", "arm"];
            args.extend_from_slice(flags);
            let opts = Options::parse(&args).unwrap();
            assert!(opts.arm);
            assert_eq!(opts.disk, !flags.contains(&"--ram-only"));
            assert_eq!(
                opts.mode,
                if flags.contains(&"--smoke") {
                    Mode::Smoke
                } else {
                    Mode::Shell
                }
            );
        }
        for flags in [
            &["--shell", "--backend", "all"][..],
            &["--smoke", "--ram", "64"],
            &["--bench", "--ram-only"],
            &["--bench", "--backend", "shadow"],
            &["--timer", "--ram-only"],
            &["--timer", "--ram", "256"],
            &["--timer", "--backend", "tlb64"],
            &["--timer", "--backend", "tlb1024"],
            &["--timer", "--arch", "rv32"],
            &["--timer", "--quick"],
        ] {
            let mut args = vec!["Image", "--arch", "arm"];
            args.extend_from_slice(flags);
            assert!(Options::parse(&args).is_err(), "{args:?}");
        }
        assert!(Options::parse(&["Image", "--arch", "arm64"]).is_err());
        let bench = ["Image", "--arch", "arm", "--bench", "--compare-cache"];
        let disk = Options::parse(&bench[..4]).unwrap();
        assert!(disk.arm && disk.disk && !disk.compare_cache && !disk.quick);
        assert_eq!(disk.backends, Backend::ALL);
        let options = Options::parse(&bench).unwrap();
        assert!(options.arm && !options.disk && options.compare_cache && !options.quick);
        assert_eq!(options.backends, Backend::ALL);
        let mut args = bench.to_vec();
        args.extend(["--quick", "--backend", "all"]);
        assert!(Options::parse(&args).unwrap().quick);
        for flags in [
            &["--ram-only"][..],
            &["--backend", "shadow"],
            &["--ram", "64"],
            &["--smoke"],
        ] {
            let mut args = bench.to_vec();
            args.extend_from_slice(flags);
            assert!(Options::parse(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn linux_modes_and_option_order() {
        let defaults = Options::parse(&["Image"]).unwrap();
        assert_eq!((defaults.mode, defaults.mib), (Mode::Shell, 128));
        assert_eq!(defaults.backends, &[Backend::Shadow]);
        assert!(defaults.disk);
        assert!(!Options::parse(&["Image", "--ram-only"]).unwrap().disk);
        let timer = Options::parse(&["Image", "--timer"]).unwrap();
        assert_eq!(timer.mode, Mode::Timer);
        assert!(!timer.disk);
        let bench = Options::parse(&["--quick", "Image", "--bench"]).unwrap();
        assert!(bench.quick && bench.disk);
        assert!(!bench.compare_cache);
        let paired = Options::parse(&["--compare-cache", "--quick", "Image", "--bench"]).unwrap();
        assert!(paired.quick && paired.compare_cache && paired.disk);
        assert_eq!(paired.backends, Backend::ALL);
        assert_eq!(bench.backends, Backend::ALL);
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
            &["Image", "--timer", "--smoke"],
            &["Image", "--bench", "--ram-only"],
            &["Image", "--bench", "--backend", "shadow"],
            &["Image", "--ram-only", "--ram-only"],
            &["Image", "--quick"],
            &["Image", "--compare-cache"],
            &["Image", "--bench", "--compare-cache", "--compare-cache"],
            &["Image", "--compare-cache", "--smoke"],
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
        assert!(Image::load(&h[..63], 128, false).is_err());
        for index in [8, 24, 32, 56, 60] {
            let mut bad = h;
            bad[index] ^= 1;
            assert!(Image::load(&bad, 128, false).is_err());
        }
        for size in [0u64, 63, (58 << 20) + 1, u64::MAX] {
            let mut bad = h;
            bad[16..24].copy_from_slice(&size.to_le_bytes());
            assert!(Image::load(&bad, 64, false).is_err());
        }
        for mib in [0, 60, 65, 514, u32::MAX] {
            assert!(Image::load(&h, mib, false).is_err());
        }
    }

    #[test]
    fn disk_tree_describes_the_same_mmio_apertures_as_the_walker() {
        let h = kernel();
        let disk = Image::load(&h, 512, true).unwrap();
        let ram = Image::load(&h, 512, false).unwrap();
        assert_eq!((ram.cpu.devices, disk.cpu.devices), (0, 1));
        for bytes in [
            b"virtio,mmio\0".as_slice(),
            b"sifive,plic-1.0.0\0",
            b"root=/dev/vda rootfstype=ext2 rw rootwait init=/init\0",
            &[PLIC.to_be_bytes(), PLIC_SIZE.to_be_bytes()].concat(),
            &[VIRTIO.to_be_bytes(), (PAGE as u32).to_be_bytes()].concat(),
        ] {
            assert!(disk.dtb.windows(bytes.len()).any(|v| v == bytes));
            assert!(!ram.dtb.windows(bytes.len()).any(|v| v == bytes));
        }
    }

    #[test]
    fn boot_registers_and_device_tree_track_ram_size() {
        let h = kernel();
        for mib in [64, 128, 252, 512] {
            let image = Image::load(&h, mib, false).unwrap();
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
                b"earlycon=sbi console=hvc0 loglevel=8 rdinit=/ram-init\0",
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
