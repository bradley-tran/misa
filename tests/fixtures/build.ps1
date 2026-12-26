$ErrorActionPreference = 'Stop'
rustc --edition=2024 --target riscv32i-unknown-none-elf -C panic=abort -C opt-level=s `
    -C strip=symbols -C "link-arg=-T$PSScriptRoot/checksum.ld" `
    "$PSScriptRoot/checksum.rs" -o "$PSScriptRoot/checksum.elf"
if ($LASTEXITCODE -ne 0) { throw "Failed to build checksum.elf" }
rustc --edition=2024 --target riscv32i-unknown-none-elf -C panic=abort -C opt-level=s `
    -C target-feature=+m,+a,+zicsr,+zifencei -C strip=symbols `
    -C "link-arg=-T$PSScriptRoot/supervisor.ld" `
    "$PSScriptRoot/supervisor.rs" -o "$PSScriptRoot/supervisor.elf"
if ($LASTEXITCODE -ne 0) { throw "Failed to build supervisor.elf" }
