mod abi;
mod elf;
#[cfg(test)]
mod guest;
mod jit;
mod linux;
#[cfg(test)]
mod reference;
mod sv32;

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
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod whp;

#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
fn run() -> Result<(), String> {
    const USAGE: &str =
        "Usage: misa [all|sum|protect|remap] [--backend shadow|tlb64|tlb256|tlb1024|all]
       misa run <program.elf> [--backend shadow|tlb64|tlb256|tlb1024|all]
       misa run-s <program.elf> [--backend shadow|tlb64|tlb256|tlb1024|all]
           ARM ELF supports shadow, tlb256 or all for both commands
       misa linux <Image> [--shell|--timer|--smoke] [--ram-only] [--ram MiB] [--backend shadow|tlb64|tlb256|tlb1024|all]
       misa linux <Image> --bench [--quick] [--compare-cache]
       misa linux <Image> --arch arm [--shell|--timer|--smoke] [--ram-only] [--ram 128] [--backend shadow|tlb256|all]
       misa linux <Image> --arch arm --bench [--quick] [--compare-cache]
       misa bench [--quick]
       misa bench arm [--quick]
       misa bench arm --profile-guided [--quick]";
    let args: Vec<_> = std::env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let (command, selection) = match args.as_slice() {
        ["linux", options @ ..] => return linux::run(linux::Options::parse(options)?),
        ["bench"] => return bench::run(false),
        ["bench", "--quick"] => return bench::run(true),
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
        ["run", path] => run_elf(path, backends, false),
        ["run-s", path] => run_elf(path, backends, true),
        ["run" | "run-s"] => Err(USAGE.into()),
        [name] => demo::run(name, backends),
        _ => Err(USAGE.into()),
    }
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
fn run_elf(path: &str, backends: &[abi::Backend], supervisor: bool) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    if elf::is_arm(&bytes).map_err(|e| format!("{path}: {e}"))? {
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
