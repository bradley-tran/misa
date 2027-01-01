//! Build the freestanding runtime using the host's Rust tools. Its PE
//! entry identifies the vector table used to start the virtual processor.
#[path = "src/abi.rs"]
mod abi;

use std::{env, fs, path::PathBuf, process::Command};

fn run(command: &mut Command) {
    let status = command.status().expect("run runtime build tool");
    assert!(status.success(), "{command:?} failed");
}

fn main() {
    for file in [
        "src/runtime.rs",
        "src/runtime/arm.rs",
        "src/runtime/rv64.rs",
        "src/rv64/atomic.rs",
        "src/rv64/supervisor.rs",
        "src/rv64/float.rs",
        "vendor/softfloat-pure/src/softfloat",
        "src/sv39.rs",
        "src/arm_system.rs",
        "src/arm_system/mmu.rs",
        "src/arm_system/shadow.rs",
        "src/arm_system/board.rs",
        "src/abi.rs",
        "src/sv32.rs",
        "src/guest.rs",
    ] {
        println!("cargo:rerun-if-changed={file}");
    }
    // ABI and board types are also compiled by plain rustc for the no_std runtime.
    let target = env::var("TARGET").unwrap();
    if target != "x86_64-pc-windows-msvc" {
        return;
    }
    println!("cargo:rustc-cfg=misa_host");
    let rustc = env::var_os("RUSTC").unwrap();
    let version = Command::new(&rustc).arg("-V").output().unwrap();
    println!(
        "cargo:rustc-env=MISA_RUSTC={}",
        String::from_utf8(version.stdout).unwrap().trim()
    );
    println!(
        "cargo:rustc-env=MISA_PROFILE={}",
        env::var("PROFILE").unwrap()
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let obj = out.join("runtime.obj");
    let exe = out.join("runtime.exe");
    run(Command::new(&rustc)
        .args([
            "src/runtime.rs",
            "--edition=2024",
            "--emit=obj",
            "--target",
            &target,
            "-O",
            "-Cpanic=abort",
            "-Cno-redzone=yes",
            "-o",
        ])
        .arg(&obj));

    let root = Command::new(&rustc)
        .args(["--print", "sysroot"])
        .output()
        .unwrap();
    let host = env::var("HOST").unwrap();
    let lld = PathBuf::from(String::from_utf8(root.stdout).unwrap().trim())
        .join("lib/rustlib")
        .join(&host)
        .join("bin")
        .join(if host.contains("windows") {
            "rust-lld.exe"
        } else {
            "rust-lld"
        });
    let base = abi::HIGH + abi::RUNTIME;
    run(Command::new(lld)
        .args([
            "-flavor",
            "link",
            "/entry:vectors",
            "/subsystem:native",
            "/nodefaultlib",
            "/fixed",
            "/machine:x64",
            "/filealign:4096",
        ])
        .arg(format!("/base:0x{base:x}"))
        .arg(format!("/out:{}", exe.display()))
        .arg(obj));

    // File and section alignment are both 4 KiB. Verify a flat copy is
    // sufficient before embedding this particular linker output.
    let image = fs::read(&exe).unwrap();
    let word = |i| u16::from_le_bytes(image[i..i + 2].try_into().unwrap()) as usize;
    let dword = |i| u32::from_le_bytes(image[i..i + 4].try_into().unwrap()) as usize;
    let pe = dword(0x3c);
    let opt = pe + 24;
    assert_eq!(dword(pe), 0x4550);
    assert_eq!(word(opt), 0x20b);
    let sections = opt + word(pe + 20);
    // PE32+ import directory: the image runs without a Windows loader.
    assert_eq!(dword(opt + 120), 0, "runtime imports");
    assert_eq!(dword(opt + 124), 0, "runtime imports");
    for i in 0..word(pe + 6) {
        let s = sections + 40 * i;
        assert_eq!(dword(s + 12), dword(s + 20), "non-flat runtime section");
    }
    assert!(dword(opt + 56) <= abi::DISPATCH_TABLE - abi::RUNTIME);
    let entry = dword(opt + 16);
    assert!(entry + size_of::<abi::Vectors>() <= image.len());
    println!("cargo:rustc-env=MISA_VECTORS={entry}");
}
