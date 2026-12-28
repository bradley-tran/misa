$ErrorActionPreference = 'Stop'
$root = rustc --print sysroot
if ($LASTEXITCODE -ne 0) { throw 'Failed to locate rustc sysroot' }
$hostTarget = (rustc -vV | Select-String '^host: ').Line.Substring(6)
$linker = Join-Path $root "lib/rustlib/$hostTarget/bin/rust-lld.exe"
$out = Join-Path $PSScriptRoot '../../target/misa-fixtures'
New-Item -ItemType Directory -Force -Path $out | Out-Null

# Use the distributed ARMv5TE core library, without Linux startup or libc.
rustc --edition=2024 --target armv5te-unknown-linux-gnueabi --emit=obj `
    -C panic=abort -C opt-level=s -C relocation-model=static `
    "$PSScriptRoot/arm-checksum.rs" -o "$out/arm-checksum.o"
if ($LASTEXITCODE -ne 0) { throw 'Failed to compile arm-checksum.rs' }
& $linker -flavor gnu -m armelf -static --gc-sections --strip-all `
    -z max-page-size=4096 -T "$PSScriptRoot/arm-checksum.ld" `
    "$out/arm-checksum.o" -o "$PSScriptRoot/arm-checksum.elf"
if ($LASTEXITCODE -ne 0) { throw 'Failed to link arm-checksum.elf' }
