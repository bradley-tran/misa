# Run after build.ps1. Keep the transcript and CPU/device status for every boot.
param([ValidateSet('rv32','arm')][string]$Arch = 'rv32')

$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    if ($Arch -eq 'arm') {
        $output = 'target/misa-linux/arm'
        $image = "$output/Image"
        $digest = '0a7c1ca514bdab940be513908f3877d7b633797a9f5a9540e42c5ec15ef13549'
        if ((Get-FileHash -Algorithm SHA256 -LiteralPath $image).Hash -ne $digest) {
            throw 'Unexpected ARM kernel. Rebuild with linux/build.ps1 -Arch arm.'
        }
        cargo test --locked --release -- --include-ignored arm::program::linux::
        if ($LASTEXITCODE -ne 0) { throw 'ARM Linux platform tests failed' }
        cargo build --locked --release
        if ($LASTEXITCODE -ne 0) { throw 'Misa build failed' }
        $run = "$output/smoke/$(Get-Date -Format 'yyyyMMdd-HHmmss-fff')"
        $failed = @()
        foreach ($round in 1, 2) {
            & target/release/misa.exe linux $image --arch arm --timer --backend all
            if ($LASTEXITCODE -ne 0) { $failed += "round $round" }
            foreach ($backend in 'shadow','tlb256') {
                $dir = "$run/$round/$backend"
                $source = "$output/$backend"
                New-Item -ItemType Directory -Path $dir -Force | Out-Null
                Copy-Item -LiteralPath "$source/status.txt","$source/serial.log" -Destination $dir
                $status = Get-Content -LiteralPath "$dir/status.txt" -Raw
                $serial = Get-Content -LiteralPath "$dir/serial.log" -Raw
                if (!$status -or !$serial -or !$status.StartsWith("PASS`n") -or
                    !$serial.Contains('Linux version 6.12.123 ') -or $serial.Contains('Kernel panic') -or
                    !$serial.Contains('clocksource: arm,sp804:') -or
                    $status -notmatch 'banner=true fetch_va=0xc[0-9a-f]{7} fetch_pa=0x0[0-7]' -or
                    $status -notmatch 'exceptions=0 ' -or
                    $status -notmatch 'timer_interrupts=1 timer_acks=1 ' -or
                    $status -notmatch 'ack_pc=0xc01799f0' -or !$status.Contains('last_pa=0x101e200c')) {
                    $failed += "$round/$backend"
                }
            }
        }
        if ($failed.Count) { throw "ARM Linux smoke failed ($($failed -join ', ')). See $run." }
        Write-Host "Passed two ARM Linux timer boots per backend. Logs in $run."
        return
    }
    $output = 'target/misa-linux'
    $image = "$output/Image"
    $hashes = @{
        Image = 'ae178bfcaa6b51eb70f953130040483fb6e040e766c61f7f2030157a447ea812'
        'rootfs.ext2' = '9051445576edffcb75ff728fc84915a3cef547609f4225f51212d8c2bb0a8bf1'
    }
    foreach ($file in $hashes.Keys) {
        if ((Get-FileHash -Algorithm SHA256 -LiteralPath "$output/$file").Hash -ne $hashes[$file]) {
            throw "Unexpected $file. Rebuild with linux/build.ps1."
        }
    }

    cargo test --locked --release -- --ignored reference::whp::linux::
    if ($LASTEXITCODE -ne 0) { throw 'WHP Linux tests failed' }
    cargo build --locked --release
    if ($LASTEXITCODE -ne 0) { throw 'Misa build failed' }

    $run = "$output/smoke/$(Get-Date -Format 'yyyyMMdd-HHmmss-fff')"
    $failed = @()
    foreach ($case in 'timer', 'ram/1', 'ram/2', 'disk/1', 'disk/2') {
        $disk = $case.StartsWith('disk')
        $flags = @('--smoke')
        if ($case -eq 'timer') { $flags = @('--timer') }
        elseif (!$disk) { $flags += '--ram-only' }
        & target/release/misa.exe linux $image @flags --ram 128 --backend all
        if ($LASTEXITCODE -ne 0) { $failed += $case }
        foreach ($backend in 'shadow', 'tlb64', 'tlb256', 'tlb1024') {
            $boots = @('')
            if ($disk) { $boots += '/boot-2' }
            foreach ($boot in $boots) {
                $dir = "$run/$case/$backend$boot"
                $source = "$output/$backend$boot"
                New-Item -ItemType Directory -Path $dir -Force | Out-Null
                Copy-Item -LiteralPath "$source/status.txt","$source/serial.log" -Destination $dir
                $status = Get-Content -LiteralPath "$dir/status.txt" -Raw
                $serial = Get-Content -LiteralPath "$dir/serial.log" -Raw
                $stage = 'mode=Smoke stage=Shutdown'
                if ($case -eq 'timer') { $stage = 'mode=Timer stage=Boot' }
                elseif ($disk -and !$boot) { $stage = 'mode=Smoke stage=Reboot' }
                if (!$status -or !$serial -or !$status.StartsWith("PASS`n") -or
                    !$status.Contains($stage) -or $serial.Contains('Kernel panic') -or
                    ($case -ne 'timer' -and !$serial.Contains('MISA init pid=1')) -or
                    ($disk -and (!$serial.Contains('MISA root vda ext2 rw') -or
                        !$serial.Contains('MISA root clean') -or !$serial.Contains('persist-ok') -or
                        $status -notmatch 'external_interrupts=[1-9]' -or !$status.Contains('io_errors=0')))) {
                    $failed += "$case/$backend$boot"
                }
            }
        }
    }
    if ($failed.Count) { throw "Linux smoke failed ($($failed -join ', ')). See $run." }
    Write-Host "Passed four timer checks, eight RAM sessions and eight disk reboot pairs. Logs in $run."
} finally {
    Pop-Location
}
