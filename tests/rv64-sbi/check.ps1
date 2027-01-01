# Boot the checked-in supervisor on a pinned, single-hart QEMU virt machine.
$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent (Split-Path -Parent $PSScriptRoot))
try {
    $output = 'target/misa-rv64-sbi'
    New-Item -ItemType Directory -Force -Path $output | Out-Null
    $elf = 'tests/fixtures/rv64-sbi.elf'
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $elf).Hash.ToLowerInvariant()
    $image = 'misa-rv64-sbi:0.10.0'
    $build = @('buildx', 'build', '--platform', 'linux/amd64', '--load',
               '-t', $image, '-f', 'tests/rv64-sbi/Dockerfile', 'tests')
    $run = @('run', '--rm', '--network', 'none', $image)
    $native = Get-Command docker -ErrorAction SilentlyContinue
    if ($native) { docker @build } else { wsl.exe --exec docker @build }
    if ($LASTEXITCODE -ne 0) { throw 'QEMU reference image build failed' }

    if ($native) { $lines = docker @run } else { $lines = wsl.exe --exec docker @run }
    $status = $LASTEXITCODE
    $lines | Set-Content -Encoding utf8 -LiteralPath "$output/qemu.log"
    if ($status -ne 0) { throw "QEMU exited with status $status (124 indicates timeout)" }
    if ($lines -cnotcontains "$hash  /guest.elf") { throw "QEMU used a different ELF" }
    $messages = @($lines | Where-Object { $_ -cin 'Sv39 active', 'Timer handled' })
    if (($messages -join '|') -cne 'Sv39 active|Timer handled') {
        throw "Missing, repeated or out-of-order guest messages. See $output/qemu.log"
    }
    $lines | Where-Object { $_ -match '^(QEMU emulator version|OpenSBI v|Domain0 Next|Runtime SBI Version)' }
    $messages
    Write-Output "QEMU shutdown passed ($hash). Transcript in $output/qemu.log"
} finally {
    Pop-Location
}
