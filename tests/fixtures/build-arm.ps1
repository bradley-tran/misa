$ErrorActionPreference = 'Stop'
$root = rustc --print sysroot
if ($LASTEXITCODE -ne 0) { throw 'Failed to locate rustc sysroot' }
$hostTarget = (rustc -vV | Select-String '^host: ').Line.Substring(6)
$linker = Join-Path $root "lib/rustlib/$hostTarget/bin/rust-lld.exe"
$out = Join-Path $PSScriptRoot '../../target/misa-fixtures'
New-Item -ItemType Directory -Force -Path $out | Out-Null

# Use the distributed ARMv5TE core library, without Linux startup or libc.
$programs = 'arm-checksum', 'arm-reg-train', 'arm-reg-filter', 'arm-reg-stride'
foreach ($name in $programs + @('arm-mixed', 'arm-dsp', 'arm-supervisor')) {
    rustc --edition=2024 --target armv5te-unknown-linux-gnueabi --emit=obj `
        -C panic=abort -C opt-level=s -C relocation-model=static `
        "$PSScriptRoot/$name.rs" -o "$out/$name.o"
    if ($LASTEXITCODE -ne 0) { throw "Failed to compile $name.rs" }
}

foreach ($name in $programs) {
    & $linker -flavor gnu -m armelf -static --gc-sections --strip-all `
        -z max-page-size=4096 -T "$PSScriptRoot/arm-checksum.ld" `
        "$out/$name.o" -o "$PSScriptRoot/$name.elf"
    if ($LASTEXITCODE -ne 0) { throw "Failed to link $name.elf" }
}

& $linker -flavor gnu -m armelf -static --gc-sections --strip-all `
    -z max-page-size=4096 -T "$PSScriptRoot/arm-supervisor.ld" `
    "$out/arm-supervisor.o" -o "$PSScriptRoot/arm-supervisor.elf"
if ($LASTEXITCODE -ne 0) { throw 'Failed to link arm-supervisor.elf' }

# The interworking and DSP programs put ARM and Thumb code on separate pages.
function New-ArmMixedElf($object, $entry, $elf) {
    & $linker -flavor gnu -m armelf -static --gc-sections --strip-all `
        -z max-page-size=4096 -T "$PSScriptRoot/arm-mixed.ld" --entry $entry `
        "$out/$object" -o "$PSScriptRoot/$elf"
    if ($LASTEXITCODE -ne 0) { throw "Failed to link $elf" }
}

# The Thumb function symbol supplies entry bit 0.
New-ArmMixedElf 'arm-mixed.o' 'arm_start'   'arm-mixed-arm.elf'
New-ArmMixedElf 'arm-mixed.o' 'thumb_start' 'arm-mixed-thumb.elf'
New-ArmMixedElf 'arm-dsp.o'   'arm_start'   'arm-dsp.elf'
