# Run after build.ps1. The runtime stops at the first verified timer enable.
$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $output = 'target/misa-linux'
    $image = "$output/Image"
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $image).Hash
    if ($hash -ne '24cc0afc7785845d90c6f97575f2c889a86843e3c0d30e13acc08c9d50c253f8') {
        throw 'Unexpected kernel image. Rebuild with linux/build.ps1.'
    }

    cargo run --locked --release -- linux $image --backend all
    if ($LASTEXITCODE -ne 0) { throw 'Linux boot failed. See target/misa-linux for diagnostics.' }
    foreach ($backend in 'shadow', 'tlb64', 'tlb256', 'tlb1024') {
        $status = Get-Content -LiteralPath "$output/$backend/status.txt"
        $serial = Get-Content -Raw -LiteralPath "$output/$backend/serial.log"
        if ($status[0] -ne 'PASS' -or
            !$serial.Contains('Linux version 6.12.123 ') -or
            !$serial.Contains('clocksource: riscv_clocksource:') -or
            $serial.Contains('Kernel panic')) {
            throw "Missing Linux boot milestones or kernel panic on $backend"
        }
    }

    cargo test --locked --release -- --ignored --exact reference::whp::linux::timer_interrupts_in_cached_loop
    if ($LASTEXITCODE -ne 0) { throw 'Cached timer interrupt test failed' }
    Write-Host 'Linux console and timer checks passed on all four backends.'
} finally {
    Pop-Location
}
