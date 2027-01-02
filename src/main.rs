mod abi;
mod devices;
mod elf;
#[cfg(test)]
mod guest;
mod jit;
mod linux;
#[cfg(test)]
mod reference;
mod rv32;
mod rv64;
mod sbi;
mod sv32;
mod sv39;

#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod arm;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
#[allow(dead_code)] // also compiled into the freestanding runtime
mod arm_system;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod bench;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod demo;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod execution;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod machine;
#[cfg(misa_host)]
mod plic;
#[cfg(misa_host)]
mod terminal;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod whp;

#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
fn run() -> Result<(), String> {
    const USAGE: &str =
        "Usage: misa [all|sum|protect|remap] [--backend shadow|tlb64|tlb256|tlb1024|all]
       misa run <program.elf> [--backend shadow|tlb64|tlb256|tlb1024|all]
       misa run-s <program.elf> [--machine rv32-sbi|rv64-sbi] [--stop-after-timer] [--backend shadow|tlb64|tlb256|tlb1024|all]
           RV64GC ELF64 (LP64, LP64F or LP64D) supports both commands on all four backends
           ARM ELF supports shadow, tlb256 or all for both commands
           SBI machines require a supervisor ELF of the matching RISC-V width
           --stop-after-timer requires rv64-sbi and stops on return from a serviced timer interrupt
       misa netbsd <kernel> [--disk <seed.img>] (--shell|--smoke) [--disposable] [--backend shadow|tlb64|tlb256|tlb1024|all]
           --shell saves to .misa/netbsd/rootfs.img on clean reboot and poweroff. Choose one backend.
           --smoke checks a private reboot pair. --disposable selects the original read-only rescue session.
           The default seed is rootfs.img beside the kernel.
       misa netbsd <kernel> [--disk <seed.img>] --bench [--quick] [--compare-cache]
           Measures boot and memory on all four backends. --compare-cache runs classic, large and reuse.
       misa linux <Image> [--shell|--timer|--smoke] [--ram-only] [--ram MiB] [--backend shadow|tlb64|tlb256|tlb1024|all]
       misa linux <Image> --bench [--quick] [--compare-cache]
       misa linux <Image> --arch arm [--shell|--timer|--smoke] [--ram-only] [--ram 128] [--backend shadow|tlb256|all]
       misa linux <Image> --arch arm --bench [--quick] [--compare-cache]
       misa linux <Image> --arch arm --bench --compare-reboot-cache [--quick]
       misa linux <Image> --arch arm --bench --compare-shadow-roots [--quick]
       misa linux <Image> --bench --compare-whp-counters [--arch arm [--ram-only]] [--quick]
       misa linux <Image> [--arch rv32|arm] [--ram MiB] [--backend name] --save <new-file>
       misa linux --resume <file> [--save <new-file>]
           F12 saves and exits with --save. Unsaved private disk changes are discarded.
       misa linux <Image> [--arch rv32|arm] --bench --compare-checkpoint [--quick]
       misa bench [--quick]
       misa bench rv64 [--quick]
       misa bench arm [--quick]
       misa bench arm --profile-guided [--quick]";
    let args: Vec<_> = std::env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let (command, selection) = match args.as_slice() {
        ["run-s", options @ ..] => {
            let (path, mode, backends) = supervisor_options(options)?;
            return run_elf(path, backends, mode);
        }
        ["netbsd", options @ ..] => return rv64::netbsd::run(options),
        ["linux", options @ ..] => return linux::run(linux::Options::parse(options)?),
        ["bench"] => return bench::run(false),
        ["bench", "--quick"] => return bench::run(true),
        ["bench", "rv64"] => return rv64::bench::run(false),
        ["bench", "rv64", "--quick"] => return rv64::bench::run(true),
        ["bench", "arm"] => return arm::run(false),
        ["bench", "arm", "--quick"] => return arm::run(true),
        ["bench", "arm", "--profile-guided"] => return arm::run_guided(false),
        ["bench", "arm", "--profile-guided", "--quick"]
        | ["bench", "arm", "--quick", "--profile-guided"] => return arm::run_guided(true),
        ["bench", ..] => return Err(USAGE.into()),
        ["-h" | "--help"] => {
            println!("{USAGE}");
            return Ok(());
        }
        [cmd @ .., "--backend", b] => (cmd, *b),
        cmd => (cmd, "shadow"),
    };
    let backends = backends(selection)?;
    match command {
        [] | ["all"] => {
            for name in demo::NAMES {
                demo::run(name, backends)?;
            }
            Ok(())
        }
        ["run", path] => run_elf(path, backends, ElfMode::Program),
        ["run"] => Err(USAGE.into()),
        [name] => demo::run(name, backends),
        _ => Err(USAGE.into()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ElfMode {
    Program,
    Supervisor,
    Rv32Sbi,
    Rv64Sbi,
    Rv64Timer,
}

fn supervisor_options<'a>(
    mut args: &[&'a str],
) -> Result<(&'a str, ElfMode, &'static [abi::Backend]), String> {
    let mut path = None;
    let mut selection = None;
    let mut mode = ElfMode::Supervisor;
    let mut timer = false;
    while !args.is_empty() {
        match args {
            ["--machine", "rv32-sbi", rest @ ..] if mode == ElfMode::Supervisor => {
                mode = ElfMode::Rv32Sbi;
                args = rest;
            }
            ["--machine", "rv64-sbi", rest @ ..] if mode == ElfMode::Supervisor => {
                mode = ElfMode::Rv64Sbi;
                args = rest;
            }
            ["--stop-after-timer", rest @ ..] if !timer => {
                timer = true;
                args = rest;
            }
            ["--backend", name, rest @ ..] if selection.is_none() => {
                selection = Some(backends(name)?);
                args = rest;
            }
            [file, rest @ ..] if path.is_none() && !file.starts_with("--") => {
                path = Some(*file);
                args = rest;
            }
            _ => return Err(format!("invalid or repeated run-s argument: {}", args[0])),
        }
    }
    if timer {
        if mode != ElfMode::Rv64Sbi {
            return Err("--stop-after-timer requires --machine rv64-sbi".into());
        }
        mode = ElfMode::Rv64Timer;
    }
    Ok((
        path.ok_or("run-s requires a supervisor ELF")?,
        mode,
        selection.unwrap_or(&[abi::Backend::Shadow]),
    ))
}

fn backends(name: &str) -> Result<&'static [abi::Backend], String> {
    use abi::Backend;
    if name == "all" {
        return Ok(&Backend::ALL);
    }
    Backend::ALL
        .iter()
        .find(|b| b.name() == name)
        .map(std::slice::from_ref)
        .ok_or_else(|| format!("unknown backend {name}"))
}

#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
fn run_elf(path: &str, backends: &[abi::Backend], mode: ElfMode) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let arch = elf::architecture(&bytes).map_err(|e| format!("{path}: {e}"))?;
    if matches!(mode, ElfMode::Rv64Sbi | ElfMode::Rv64Timer) {
        if arch != elf::Arch::Rv64 {
            return Err(format!(
                "{path}: --machine rv64-sbi requires an RV64 supervisor ELF"
            ));
        }
        return rv64::board::run(&bytes, backends, mode == ElfMode::Rv64Timer)
            .map_err(|e| format!("{path}: {e}"));
    }
    if mode == ElfMode::Rv32Sbi {
        if arch != elf::Arch::Rv32 {
            return Err(format!(
                "{path}: --machine rv32-sbi requires an RV32 supervisor ELF"
            ));
        }
        return rv32::supervisor::run(&bytes, backends).map_err(|e| format!("{path}: {e}"));
    }
    let supervisor = mode == ElfMode::Supervisor;
    if arch == elf::Arch::Rv64 {
        return rv64::run(&bytes, backends, supervisor).map_err(|e| format!("{path}: {e}"));
    }
    if arch == elf::Arch::Arm {
        return arm::run_elf(&bytes, backends, supervisor).map_err(|e| format!("{path}: {e}"));
    }
    let image = if supervisor {
        elf::Image::load_supervisor(&bytes)
    } else {
        elf::Image::load(&bytes)
    }
    .map_err(|e| format!("{path}: {e}"))?;
    let mut first: Option<machine::Report> = None;
    for &backend in backends {
        let report = machine::Machine::from_image(&image, backend)?.run()?;
        if let Some(reference) = &first {
            reference
                .compare(&report)
                .map_err(|e| format!("{}: {e}", backend.name()))?;
        }
        let cpu = &report.cpu;
        let result = match report.outcome {
            abi::Outcome::Result(value) => format!("result = {value:#010x}"),
            abi::Outcome::Trap => format!(
                "trap at PC {:#010x}, scause={}, stval={:#010x}",
                cpu.sepc, cpu.scause, cpu.stval
            ),
            abi::Outcome::Break => return Err("unexpected built-in stop".into()),
        };
        println!("{:7} {result}", backend.name());
        println!(
            "        {} blocks executed, {} translated ({} bytes), {} cache flushes, {} WHP returns",
            abi::BLOCK_LIMIT - cpu.blocks_left,
            report.translations,
            report.code_bytes,
            report.flushes,
            report.whp_returns
        );
        if first.is_none() {
            first = Some(report);
        }
    }
    if first.is_some_and(|r| r.outcome == abi::Outcome::Trap) {
        return Err(format!("{path}: unhandled guest exception"));
    }
    Ok(())
}

#[cfg(not(all(windows, target_arch = "x86_64", target_env = "msvc")))]
fn run() -> Result<(), String> {
    Err("Running Misa requires x86_64-pc-windows-msvc and Windows Hypervisor Platform".into())
}

fn main() -> std::process::ExitCode {
    if let Err(error) = run() {
        eprintln!("misa: {error}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(misa_host)]
    #[test]
    fn rv64_supervisor_requires_physical_layout_and_rejects_rv32_machine() {
        let path = "tests/fixtures/rv64-checksum.elf";
        let err = run_elf(path, &abi::Backend::ALL, ElfMode::Supervisor).unwrap_err();
        assert!(err.contains("identity-linked"));
        let err = run_elf(path, &abi::Backend::ALL, ElfMode::Rv32Sbi).unwrap_err();
        assert!(err.contains("requires an RV32 supervisor ELF"));
        for other in [
            "tests/fixtures/rv32-sbi.elf",
            "tests/fixtures/arm-supervisor.elf",
        ] {
            let err = run_elf(other, &abi::Backend::ALL, ElfMode::Rv64Sbi).unwrap_err();
            assert!(err.contains("requires an RV64 supervisor ELF"));
        }
    }

    #[test]
    fn run_s_machine_is_optional_and_unambiguous() {
        assert_eq!(
            supervisor_options(&["x"]).unwrap(),
            ("x", ElfMode::Supervisor, &[abi::Backend::Shadow][..])
        );
        for args in [
            ["x", "--machine", "rv32-sbi", "--backend", "all"],
            ["--backend", "all", "x", "--machine", "rv32-sbi"],
        ] {
            assert_eq!(
                supervisor_options(&args).unwrap(),
                ("x", ElfMode::Rv32Sbi, &abi::Backend::ALL[..])
            );
            let args = args.map(|s| if s == "rv32-sbi" { "rv64-sbi" } else { s });
            assert_eq!(
                supervisor_options(&args).unwrap(),
                ("x", ElfMode::Rv64Sbi, &abi::Backend::ALL[..])
            );
        }
        assert_eq!(
            supervisor_options(&["--stop-after-timer", "x", "--machine", "rv64-sbi"]).unwrap(),
            ("x", ElfMode::Rv64Timer, &[abi::Backend::Shadow][..])
        );
        for args in [
            &["x", "--machine"][..],
            &["x", "--stop-after-timer"],
            &["x", "--machine", "rv32-sbi", "--stop-after-timer"],
            &[
                "x",
                "--machine",
                "rv64-sbi",
                "--stop-after-timer",
                "--stop-after-timer",
            ],
            &["x", "--machine", "arm"],
            &["x", "--machine", "rv32-sbi", "--machine", "rv32-sbi"],
            &["x", "--machine", "rv64-sbi", "--machine", "rv32-sbi"],
            &["x", "--machine", "rv64-sbi", "--machine", "rv64-sbi"],
            &["x", "--backend", "all", "--backend", "shadow"],
            &["--machine", "rv32-sbi"],
            &["x", "y"],
            &["x", "--ram", "128"],
        ] {
            assert!(supervisor_options(args).is_err(), "{args:?}");
        }
    }
}
