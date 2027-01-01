$ErrorActionPreference = 'Stop'
# Keep the distributed bare-metal target's LP64 ABI, disabling both
# extensions and the component features that also enable them.
rustc --edition=2024 --target riscv64imac-unknown-none-elf -C panic=abort -C opt-level=s `
    -C target-feature=-c,-zca,-a,-zaamo,-zalrsc -C code-model=medium -C strip=symbols `
    -C "link-arg=-T$PSScriptRoot/rv64-checksum.ld" -C link-arg=--no-relax `
    "$PSScriptRoot/rv64-checksum.rs" -o "$PSScriptRoot/rv64-checksum.elf"
if ($LASTEXITCODE -ne 0) { throw "Failed to build rv64-checksum.elf" }
# Keep A enabled for both atomic examples. All three use the same layout.
rustc --edition=2024 --target riscv64imac-unknown-none-elf -C panic=abort -C opt-level=s `
    -C target-feature=-c,-zca,+zifencei -C code-model=medium -C strip=symbols `
    -C "link-arg=-T$PSScriptRoot/rv64-checksum.ld" -C link-arg=--no-relax `
    "$PSScriptRoot/rv64-atomics.rs" -o "$PSScriptRoot/rv64-atomics.elf"
if ($LASTEXITCODE -ne 0) { throw "Failed to build rv64-atomics.elf" }
# Same source, layout and optimization, with the target's default C extension.
rustc --edition=2024 --target riscv64imac-unknown-none-elf -C panic=abort -C opt-level=s `
    -C target-feature=+zifencei -C code-model=medium -C strip=symbols `
    -C "link-arg=-T$PSScriptRoot/rv64-checksum.ld" -C link-arg=--no-relax `
    "$PSScriptRoot/rv64-atomics.rs" -o "$PSScriptRoot/rv64-atomics-c.elf"
if ($LASTEXITCODE -ne 0) { throw "Failed to build rv64-atomics-c.elf" }
# LP64D with the target's default floating-point and compressed instructions.
rustc --edition=2024 --target riscv64gc-unknown-none-elf -C panic=abort -C opt-level=s `
    -C code-model=medium -C strip=symbols `
    -C "link-arg=-T$PSScriptRoot/rv64-checksum.ld" -C link-arg=--no-relax `
    "$PSScriptRoot/rv64-float.rs" -o "$PSScriptRoot/rv64-float.elf"
if ($LASTEXITCODE -ne 0) { throw "Failed to build rv64-float.elf" }
# The RV32 supervisor linker script also places the two RV64 user pages
# on separate 4 KiB boundaries in the low, identity-linked image.
rustc --edition=2024 --target riscv64gc-unknown-none-elf -C panic=abort -C opt-level=s `
    -C code-model=medium -C strip=symbols -C link-arg=--no-relax `
    -C "link-arg=-T$PSScriptRoot/supervisor.ld" `
    "$PSScriptRoot/rv64-supervisor.rs" -o "$PSScriptRoot/rv64-supervisor.elf"
if ($LASTEXITCODE -ne 0) { throw "Failed to build rv64-supervisor.elf" }
rustc --edition=2024 --target riscv64gc-unknown-none-elf -C panic=abort -C opt-level=s `
    -C code-model=medium -C strip=symbols -C link-arg=--no-relax `
    -C "link-arg=-T$PSScriptRoot/rv64-sbi.ld" `
    "$PSScriptRoot/rv64-sbi.rs" -o "$PSScriptRoot/rv64-sbi.elf"
if ($LASTEXITCODE -ne 0) { throw "Failed to build rv64-sbi.elf" }
