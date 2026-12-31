//! Linux command-line options and the RV32 raw Image boot protocol.
use crate::abi::*;
use crate::rv32::{self, Boot as Image};

#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod boot;
#[cfg(misa_host)]
pub(crate) mod checkpoint;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
pub(crate) mod disk;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
pub(crate) mod measure;
pub(crate) mod session;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
pub(crate) mod terminal;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
pub(crate) mod whp_bench;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
pub use boot::run;

const ENTRY: u32 = 4 << 20;
const TIMEBASE: u32 = Rv32Config::TIMEBASE;

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Mode {
    Timer,
    Shell,
    Smoke,
    Bench,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Comparison {
    Cache,
    Whp,
    Reboot,
    Roots,
    Checkpoint,
}

pub struct Options<'a> {
    path: &'a str,
    resume: bool,
    save: Option<&'a str>,
    arm: bool,
    mode: Mode,
    mib: u32,
    disk: bool,
    quick: bool,
    comparison: Option<Comparison>,
    backends: &'static [Backend],
}

impl<'a> Options<'a> {
    pub fn parse(mut args: &[&'a str]) -> Result<Self, String> {
        let mut path = None;
        let mut resume = None;
        let mut save = None;
        let mut arch = None;
        let mut mode = None;
        let mut ram_only = false;
        let mut quick = false;
        let mut comparison = None;
        let mut mib = None;
        let mut selection = None;
        while !args.is_empty() {
            match args {
                ["--save", file, rest @ ..]
                    if save.is_none() && !file.starts_with("--") && !file.is_empty() =>
                {
                    save = Some(*file);
                    args = rest;
                }
                ["--resume", file, rest @ ..]
                    if resume.is_none() && !file.starts_with("--") && !file.is_empty() =>
                {
                    resume = Some(*file);
                    args = rest;
                }
                ["--compare-checkpoint", rest @ ..] if comparison.is_none() => {
                    comparison = Some(Comparison::Checkpoint);
                    args = rest;
                }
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
                ["--compare-cache", rest @ ..] if comparison.is_none() => {
                    comparison = Some(Comparison::Cache);
                    args = rest;
                }
                ["--compare-whp-counters", rest @ ..] if comparison.is_none() => {
                    comparison = Some(Comparison::Whp);
                    args = rest;
                }
                ["--compare-reboot-cache", rest @ ..] if comparison.is_none() => {
                    comparison = Some(Comparison::Reboot);
                    args = rest;
                }
                ["--compare-shadow-roots", rest @ ..] if comparison.is_none() => {
                    comparison = Some(Comparison::Roots);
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
        if resume.is_some()
            && (path.is_some() || arch.is_some() || mib.is_some() || selection.is_some())
        {
            return Err("--resume supplies its own kernel, architecture, RAM and backend".into());
        }
        if (resume.is_some() || save.is_some()) && (mode != Mode::Shell || ram_only) {
            return Err("--save and --resume require a disk shell".into());
        }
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
        if comparison.is_some() && mode != Mode::Bench {
            return Err("Linux comparisons require --bench".into());
        }
        if comparison == Some(Comparison::Reboot) && (!arm || ram_only) {
            return Err("--compare-reboot-cache requires an ARM disk benchmark".into());
        }
        if comparison == Some(Comparison::Roots) && (!arm || ram_only) {
            return Err(
                "--compare-shadow-roots requires --arch arm and runs both RAM and disk benchmarks"
                    .into(),
            );
        }
        if quick && mode != Mode::Bench {
            return Err("--quick requires --bench".into());
        }
        if mode == Mode::Bench && ram_only && !(arm && comparison == Some(Comparison::Whp)) {
            return Err("--bench --ram-only requires --arch arm --compare-whp-counters".into());
        }
        if mode == Mode::Bench
            && (mib.unwrap_or(128) != 128 || selection.is_some_and(|b| b != Backend::ALL))
        {
            return Err("--bench requires 128 MiB and all backends".into());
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
            resume: resume.is_some(),
            save,
            path: path.or(resume).ok_or("linux requires a kernel Image")?,
            arm,
            mode,
            mib: mib.unwrap_or(rv32::DEFAULT_MIB),
            disk: !ram_only
                && mode != Mode::Timer
                && !(arm && comparison == Some(Comparison::Cache)),
            quick,
            comparison,
            backends,
        })
    }
}

fn load(kernel: &[u8], mib: u32, disk: bool) -> Result<Image<'_>, String> {
    let config = rv32::board(mib, disk)?;
    let dtb_pa = config.dtb_pa();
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
        return Err("expected a raw little-endian RV32 S-mode Linux Image (v0.2, no EFI)".into());
    }
    let size = qword(16);
    if size < kernel.len() as u64 || size > (dtb_pa - ENTRY) as u64 {
        return Err("invalid Linux Image size or overlap with device tree".into());
    }
    let args = if disk {
        "earlycon=sbi console=hvc0 loglevel=8 root=/dev/vda rootfstype=ext2 rw rootwait init=/init"
    } else {
        "earlycon=sbi console=hvc0 loglevel=8 rdinit=/ram-init"
    };
    Image::new(config, ENTRY, vec![(ENTRY, kernel)], Some(args), ENTRY)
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
    fn whp_comparison_selects_only_supported_workloads() {
        let flag = "--compare-whp-counters";
        let rv = Options::parse(&[flag, "Image", "--bench"]).unwrap();
        assert!(rv.comparison == Some(Comparison::Whp) && rv.disk && !rv.arm);
        let mut arm = vec!["Image", "--arch", "arm", "--bench", flag, "--quick"];
        assert!(Options::parse(&arm).unwrap().disk);
        arm.push("--ram-only");
        let ram = Options::parse(&arm).unwrap();
        assert!(ram.comparison == Some(Comparison::Whp) && ram.quick && !ram.disk);
        for args in [
            &["Image", flag][..],
            &["Image", "--smoke", flag],
            &["Image", "--bench", flag, flag],
            &["Image", "--bench", flag, "--compare-cache"],
            &["Image", "--bench", flag, "--ram-only"],
            &["Image", "--bench", flag, "--backend", "shadow"],
        ] {
            assert!(Options::parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn reboot_cache_requires_arm_disk_and_all_backends() {
        let flag = "--compare-reboot-cache";
        let args = [flag, "--arch", "arm", "Image", "--bench"];
        let opts = Options::parse(&args).unwrap();
        assert_eq!(opts.comparison, Some(Comparison::Reboot));
        assert!(opts.disk && opts.arm && !opts.quick && opts.backends == Backend::ALL);
        assert!(
            Options::parse(&[args.as_slice(), &["--quick", "--backend", "all"]].concat())
                .unwrap()
                .quick
        );
        assert!(Options::parse(&args[..4]).is_err());
        assert!(Options::parse(&["Image", "--bench", flag]).is_err());
        for extra in [
            &[flag][..],
            &["--ram-only"],
            &["--compare-cache"],
            &["--compare-whp-counters"],
            &["--ram", "64"],
            &["--backend", "shadow"],
        ] {
            assert!(Options::parse(&[args.as_slice(), extra].concat()).is_err());
        }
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
        assert!(disk.arm && disk.disk && disk.comparison.is_none() && !disk.quick);
        assert_eq!(disk.backends, Backend::ALL);
        let options = Options::parse(&bench).unwrap();
        assert!(
            options.arm
                && !options.disk
                && options.comparison == Some(Comparison::Cache)
                && !options.quick
        );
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
    fn checkpoint_modes_own_their_configuration() {
        let new = Options::parse(&[
            "--save",
            "one.misa",
            "Image",
            "--arch",
            "arm",
            "--backend",
            "tlb256",
        ])
        .unwrap();
        assert!(new.arm && new.disk && !new.resume && new.save == Some("one.misa"));
        let resume = Options::parse(&["--resume", "one.misa", "--save", "two.misa"]).unwrap();
        assert!(resume.resume && resume.path == "one.misa" && resume.save == Some("two.misa"));
        for arch in ["arm", "rv32"] {
            let bench = Options::parse(&[
                "Image",
                "--bench",
                "--arch",
                arch,
                "--quick",
                "--compare-checkpoint",
            ])
            .unwrap();
            assert!(
                bench.disk
                    && bench.quick
                    && bench.comparison == Some(Comparison::Checkpoint)
                    && bench.backends == Backend::ALL
            );
        }
        for args in [
            &["--resume", "x", "Image"][..],
            &["--resume", "x", "--arch", "rv32"],
            &["--resume", "x", "--backend", "shadow"],
            &["--resume", "x", "--ram", "128"],
            &["--resume", "x", "--smoke"],
            &["--resume", "x", "--ram-only"],
            &["Image", "--save", "x", "--ram-only"],
            &["Image", "--save", "x", "--bench"],
            &["Image", "--save", "x", "--save", "y"],
            &["--resume", "--shell"],
            &["Image", "--compare-checkpoint"],
            &[
                "Image",
                "--bench",
                "--compare-checkpoint",
                "--compare-cache",
            ],
            &["Image", "--bench", "--compare-checkpoint", "--ram-only"],
            &[
                "Image",
                "--bench",
                "--compare-checkpoint",
                "--backend",
                "shadow",
            ],
        ] {
            assert!(Options::parse(args).is_err(), "{args:?}");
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
        assert!(bench.comparison.is_none());
        let paired = Options::parse(&["--compare-cache", "--quick", "Image", "--bench"]).unwrap();
        assert!(paired.quick && paired.comparison == Some(Comparison::Cache) && paired.disk);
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
    fn shadow_roots_run_the_whole_arm_suite() {
        let flag = "--compare-shadow-roots";
        let args = ["Image", "--bench", "--arch", "arm", flag, "--quick"];
        let opts = Options::parse(&args).unwrap();
        assert_eq!(opts.comparison, Some(Comparison::Roots));
        assert!(opts.disk && opts.quick && opts.backends == Backend::ALL);
        for extra in [
            &["--ram-only"][..],
            &[flag],
            &["--compare-cache"],
            &["--backend", "shadow"],
        ] {
            assert!(Options::parse(&[args.as_slice(), extra].concat()).is_err());
        }
        assert!(Options::parse(&["Image", "--bench", flag]).is_err());
        assert!(Options::parse(&["Image", "--arch", "arm", flag]).is_err());
    }

    #[test]
    fn reject_wrong_image_type_size_and_layout() {
        let h = kernel();
        assert!(load(&h[..63], 128, false).is_err());
        for index in [8, 24, 32, 56, 60] {
            let mut bad = h;
            bad[index] ^= 1;
            assert!(load(&bad, 128, false).is_err());
        }
        for size in [0u64, 63, (58 << 20) + 1, u64::MAX] {
            let mut bad = h;
            bad[16..24].copy_from_slice(&size.to_le_bytes());
            assert!(load(&bad, 64, false).is_err());
        }
        for mib in [0, 60, 65, 514, u32::MAX] {
            assert!(load(&h, mib, false).is_err());
        }
    }

    #[test]
    fn disk_tree_describes_the_same_mmio_apertures_as_the_walker() {
        let h = kernel();
        let disk = load(&h, 512, true).unwrap();
        let ram = load(&h, 512, false).unwrap();
        assert!(!ram.cpu.config.has_disk());
        assert!(disk.cpu.config.has_disk());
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
            let image = load(&h, mib, false).unwrap();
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
