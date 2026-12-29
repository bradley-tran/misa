# Run after build.ps1. Keep the transcript and CPU/device status for every boot.
param([ValidateSet('rv32','arm')][string]$Arch = 'rv32')

$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    if ($Arch -eq 'arm') {
        $output = 'target/misa-linux/arm'
        $image = "$output/Image"
        $hashes = @{
            Image = '2552c08ab19de0a33712fa9e10d8f717f30b1e3b28c59a3478a4c8bc7df53d73'
            'System.map' = 'df63c5f8ad399eec2b97cdb88cb6afb0e192e3749d0637e366c1ae73f65e60a4'
            'rootfs.ext2' = '83a4510772e5d3a6e223e3bc1f735e8665b098e4551fbb1b4294e11b800e12cf'
            busybox = 'bf1e9f973e097c3a608fc25fbc13c038d5d29ad5771eef8864714336cbcde665'
        }
        # Ordinary smoke sessions also support the v0.7.0 artifacts.
        if (Test-Path -LiteralPath "$output/benchmark.ext2") {
            $hashes['benchmark.ext2'] = 'b12481a9823741857ea3fc0b94fe9d030ed213588f1032494ebc2bece98e9469'
            $hashes['workload.elf.txt'] = '3e94133ddff0667c7187c744538a229893c0d87aa6455ad0d1d9ed88d91cef82'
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
        function Get-MisaDiskHash([string]$Path) {
            if (Test-Path -LiteralPath $Path) {
                return (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash
            }
            return 'absent'
        }
        $before = @{}
        foreach ($path in "$output/rootfs.ext2","$output/benchmark.ext2",'.misa/arm/rootfs.ext2','.misa/rootfs.ext2') {
            $before[$path] = Get-MisaDiskHash $path
        }
        $transcripts = @{}
        $savedFiles = @{}
        foreach ($case in 'timer/1','timer/2','ram/1','ram/2','disk/1','disk/2') {
            $kind = $case.Split('/')[0]
            $cache = if ($kind -eq 'disk') { 'ArmDisk' } else { 'Reuse' }
            $flags = @('--smoke')
            $boots = @('')
            if ($kind -eq 'timer') { $flags = @('--timer') }
            elseif ($kind -eq 'ram') { $flags += '--ram-only' }
            else { $boots += '/boot-2' }
            & target/release/misa.exe linux $image --arch arm @flags --backend all
            if ($LASTEXITCODE -ne 0) { $failed += $case }
            foreach ($backend in 'shadow','tlb256') {
                $saved = $null
                foreach ($boot in $boots) {
                    $label = "$case/$backend$boot"
                    $dir = "$run/$label"
                    $source = "$output/$backend$boot"
                    New-Item -ItemType Directory -Path $dir -Force | Out-Null
                    Copy-Item -LiteralPath "$source/status.txt","$source/serial.log" -Destination $dir
                    $status = Get-Content -LiteralPath "$dir/status.txt" -Raw
                    $serial = Get-Content -LiteralPath "$dir/serial.log" -Raw
                    if ($kind -ne 'disk') {
                        $digest = (Get-FileHash -Algorithm SHA256 -LiteralPath "$dir/serial.log").Hash
                        if (($transcripts.ContainsKey($kind) -and $transcripts[$kind] -ne $digest) -or
                            $status -notmatch 'disk=false root_clean=false block_interrupts=0 block_mmio=0') {
                            $failed += "$label diskless transcript or device state"
                        }
                        $transcripts[$kind] = $digest
                    }
                    if (!$status -or !$serial -or !$status.StartsWith("PASS`n") -or
                        $status -notmatch "cache=$cache l2_probes=[1-9]\d* l2_hits=[1-9]" -or
                        !$serial.Contains('Linux version 6.12.123 ') -or $serial.Contains('Kernel panic') -or
                        !$serial.Contains('clocksource: arm,sp804:') -or
                        $status -notmatch 'banner=true fetch_va=0xc[0-9a-f]{7} fetch_pa=0x0[0-7]' -or
                        $status -notmatch 'ack_pc=0x([0-9a-f]{8})') {
                        $failed += $label
                        continue
                    }
                    $ack = [Convert]::ToUInt32($Matches[1],16)
                    if ($ack -lt $start -or $ack -ge $end) { $failed += "$label timer handler" }
                    if ($kind -eq 'timer') {
                        if (!$status.Contains('mode=Timer stage=Boot') -or
                            $status -notmatch 'exceptions=0 ' -or
                            $status -notmatch 'timer_interrupts=1 timer_acks=1 ' -or
                            !$status.Contains('last_pa=0x101e200c')) {
                            $failed += "$label timer"
                        }
                        continue
                    }
                    if (!$serial.Contains('console [ttyAMA0] enabled') -or !$serial.Contains('MISA init pid=1') -or
                        !$serial.Contains('misa# ') -or !$status.Contains('undefined=0 ') -or
                        $status -notmatch 'uart_interrupts=[1-9]\d* rx_bytes=[1-9]' -or
                        (!$boot -and (!$serial.Contains('awake') -or
                            $status -notmatch 'sleep_ticks=[1-9]\d{6,} sleep_irqs=[1-9]'))) {
                        $failed += "$label shell"
                    }
                    if ($kind -eq 'disk' -and !$boot) {
                        if (!$status.Contains('mode=Smoke stage=Reboot') -or
                            !$status.Contains('poweroff=0 reboot=1') -or !$status.Contains('last_pa=0x10000040')) {
                            $failed += "$label reboot"
                        }
                    } elseif (!$status.Contains('mode=Smoke stage=Shutdown') -or
                        !$status.Contains('poweroff=1 reboot=0') -or !$status.Contains('last_pa=0x100001fc')) {
                        $failed += "$label poweroff"
                    }
                    if ($kind -ne 'disk') { continue }
                    if (!$serial.Contains('MISA root vda ext2 rw') -or !$serial.Contains('MISA root clean') -or
                        $serial -notmatch '(?m)^persist-ok\r?$' -or
                        $status -notmatch 'disk=true root_clean=true block_interrupts=[1-9]' -or
                        $status -notmatch 'reads=[1-9]\d* writes=[1-9]\d* read_bytes=[1-9]\d* written_bytes=[1-9]\d* flush_requests=\d+ io_errors=0\b' -or
                        $serial -notmatch '(?m)^([a-f0-9]{64})  /misa-persist\r?$') {
                        $failed += "$label disk"
                    } elseif (!$boot) {
                        $saved = $Matches[1]
                        if ($savedFiles.ContainsKey($saved)) { $failed += "$label reused persistence token" }
                        $savedFiles[$saved] = $true
                    } elseif ($saved -ne $Matches[1]) {
                        $failed += "$label changed file digest"
                    }
                }
            }
        }
        foreach ($path in $before.Keys) {
            if ((Get-MisaDiskHash $path) -ne $before[$path]) { $failed += "$path changed" }
        }
        if ($failed.Count) { throw "ARM Linux smoke failed ($($failed -join ', ')). See $run." }
        Write-Host "Passed two timer boots, two RAM sessions and two disk reboot pairs per ARM backend. Logs in $run."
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
