mod abi;
mod jit;
mod sv32;

#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod bench;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod demo;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod machine;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod whp;

#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
fn run() -> Result<(), String> {
    use abi::Backend;
    const USAGE: &str = "Usage: misa [all|sum|protect|remap] [--backend shadow|tlb64|tlb256|tlb1024|all]\n       misa bench [--quick]";
    let args: Vec<_> = std::env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let (demo, selection) = match args.as_slice() {
        ["bench"] => return bench::run(false),
        ["bench", "--quick"] => return bench::run(true),
        ["-h" | "--help"] => {
            println!("{USAGE}");
            return Ok(());
        }
        [] => ("all", "shadow"),
        ["--backend", b] => ("all", *b),
        [name] => (*name, "shadow"),
        [name, "--backend", b] => (*name, *b),
        _ => return Err(USAGE.into()),
    };
    let backends = if selection == "all" {
        &Backend::ALL[..]
    } else {
        std::slice::from_ref(
            Backend::ALL
                .iter()
                .find(|b| b.name() == selection)
                .ok_or(USAGE)?,
        )
    };
    if demo == "all" {
        for name in demo::NAMES {
            demo::run(name, backends)?;
        }
    } else {
        demo::run(demo, backends)?;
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
