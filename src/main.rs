mod abi;
mod jit;
mod sv32;

#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod demo;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod machine;
#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod whp;

#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let demo = args.next().unwrap_or_else(|| "all".into());
    if args.next().is_some() {
        return Err("Usage: misa [all|sum|protect|remap]".into());
    }
    match demo.as_str() {
        "-h" | "--help" => println!("Usage: misa [all|sum|protect|remap]"),
        "all" => {
            for name in demo::NAMES {
                demo::run(name)?;
            }
        }
        name => demo::run(name)?,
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
