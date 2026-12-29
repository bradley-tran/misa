# Run after build.ps1. Keep the transcript and CPU/device status for every boot.
param([ValidateSet('rv32','arm')][string]$Arch = 'rv32')

$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    if ($Arch -eq 'arm') {
        $output = 'target/misa-linux/arm'
        $image = "$output/Image"
        $hashes = @{
            Image = '7415ab18d142d6e2ab7bf51cc8ab30f1c6cb92b66ddb95b2bed5631a1e296e15'
            'System.map' = '5c4d2ddb6e8c12f141706a6ca7e9ef5d8df8441e7ea1024be2f8275431674b31'
            busybox = 'bf1e9f973e097c3a608fc25fbc13c038d5d29ad5771eef8864714336cbcde665'
        }
        foreach ($file in $hashes.Keys) {
            if ((Get-FileHash -Algorithm SHA256 -LiteralPath "$output/$file").Hash -ne $hashes[$file]) {
                throw "Unexpected ARM $file. Rebuild with linux/build.ps1 -Arch arm."
            }
        }
        # Locate the handler in this build rather than relying on a fixed PC.
        $symbol = Select-String -Path "$output/System.map" -Pattern ' t sp804_timer_interrupt$' -Context 0,1
        if (!$symbol) { throw 'Missing SP804 handler' }
        $start = [Convert]::ToUInt32($symbol.Line.Substring(0,8),16)
        $end = [Convert]::ToUInt32($symbol.Context.PostContext[0].Substring(0,8),16)
        cargo test --locked --release -- --include-ignored arm::program::linux::
        if ($LASTEXITCODE -ne 0) { throw 'ARM Linux platform tests failed' }
        cargo build --locked --release
        if ($LASTEXITCODE -ne 0) { throw 'Misa build failed' }
        $run = "$output/smoke/$(Get-Date -Format 'yyyyMMdd-HHmmss-fff')"
        $failed = @()
        $transcripts = @{}
        foreach ($case in 'timer/1','timer/2','ram/1','ram/2') {
            $timer = $case.StartsWith('timer')
            $mode = if ($timer) { '--timer' } else { '--smoke' }
            & target/release/misa.exe linux $image --arch arm $mode --backend all
            if ($LASTEXITCODE -ne 0) { $failed += $case }
            foreach ($backend in 'shadow','tlb256') {
                $dir = "$run/$case/$backend"
                $source = "$output/$backend"
                New-Item -ItemType Directory -Path $dir -Force | Out-Null
                Copy-Item -LiteralPath "$source/status.txt","$source/serial.log" -Destination $dir
                $status = Get-Content -LiteralPath "$dir/status.txt" -Raw
                $serial = Get-Content -LiteralPath "$dir/serial.log" -Raw
                $digest = (Get-FileHash -Algorithm SHA256 -LiteralPath "$dir/serial.log").Hash
                if ($transcripts.ContainsKey($mode) -and $transcripts[$mode] -ne $digest) {
                    $failed += "$case/$backend transcript"
                }
                $transcripts[$mode] = $digest
                if (!$status -or !$serial -or !$status.StartsWith("PASS`n") -or
                    $status -notmatch 'cache=Reuse l2_probes=[1-9]\d* l2_hits=[1-9]' -or
                    !$serial.Contains('Linux version 6.12.123 ') -or $serial.Contains('Kernel panic') -or
                    !$serial.Contains('clocksource: arm,sp804:') -or
                    $status -notmatch 'banner=true fetch_va=0xc[0-9a-f]{7} fetch_pa=0x0[0-7]' -or
                    $status -notmatch 'ack_pc=0x([0-9a-f]{8})') {
                    $failed += "$case/$backend"
                    continue
                }
                $ack = [Convert]::ToUInt32($Matches[1],16)
                if ($ack -lt $start -or $ack -ge $end) { $failed += "$case/$backend timer handler" }
                if ($timer) {
                    if (!$status.Contains('mode=Timer stage=Boot') -or
                        $status -notmatch 'exceptions=0 ' -or
                        $status -notmatch 'timer_interrupts=1 timer_acks=1 ' -or
                        !$status.Contains('last_pa=0x101e200c')) {
                        $failed += "$case/$backend timer"
                    }
                } elseif (!$status.Contains('mode=Smoke stage=Shutdown') -or
                    !$serial.Contains('console [ttyAMA0] enabled') -or !$serial.Contains('MISA init pid=1') -or
                    !$serial.Contains('misa# ') -or !$serial.Contains('awake') -or
                    !$status.Contains('last_pa=0x100001fc') -or !$status.Contains('undefined=0 ') -or
                    $status -notmatch 'uart_interrupts=[1-9]\d* rx_bytes=[1-9]\d* poweroff=1' -or
                    $status -notmatch 'sleep_ticks=[1-9]\d{6,} sleep_irqs=[1-9]') {
                    $failed += "$case/$backend shell"
                }
            }
        }
        if ($failed.Count) { throw "ARM Linux smoke failed ($($failed -join ', ')). See $run." }
        Write-Host "Passed two timer boots and two RAM sessions per ARM backend. Logs in $run."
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
