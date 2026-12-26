# Run after build.ps1. Keep the transcript and CPU/device status for every boot.
$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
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
