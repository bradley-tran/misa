# Boot the same stock ELF on QEMU and Misa, diskless by default.
param([switch]$Shell, [switch]$Reboot, [switch]$Bench, [switch]$CompareCache)
$ErrorActionPreference = 'Stop'
if ($CompareCache) { $Bench = $true }
if (($Shell -and $Reboot) -or ($Bench -and ($Shell -or $Reboot))) {
    throw 'Choose -Shell, -Reboot, -Bench or -CompareCache'
}
$withDisk = $Shell -or $Reboot -or $Bench
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $output = 'target/misa-netbsd'
    $kernel = "$output/netbsd-GENERIC64"
    & "$PSScriptRoot/build.ps1" -KernelOnly:(!$withDisk)
    $hash = '5eaf8e79972b830e740a4de1e22f09a3e8ccfa5d2a941edc5e9570dfe2319d9a'
    $run = "$output/smoke/$(Get-Date -Format 'yyyyMMdd-HHmmss-fff')"
    New-Item -ItemType Directory -Path $run -Force | Out-Null

    function Assert-MisaNetBsdConsole([string]$Text, [string]$Label) {
        if ($Text -match 'panic:|fatal (trap|exception)|Stopped in |db>') { throw "$Label kernel failure" }
        $pos = 0
        foreach ($marker in 'NetBSD start','0x0000_0000_8020_0080','0x0000_0000_0000_0000',
                 '0x0000_0000_87e0_0000','NetBSD/riscv (fdt) booting','NetBSD 11.1 (GENERIC64) #0',
                 'RISC-V PLIC','ns16550a','com0: console','com0: interrupting on plic0 irq 10') {
            $pos = $Text.IndexOf($marker, $pos, [StringComparison]::Ordinal)
            if ($pos -lt 0) { throw "$Label missing or out of order $marker" }
        }
    }

    function Assert-MisaNetBsdShell([string]$Text, [string]$Label) {
        $markers = '(?s)VirtIO-MMIO-v2.*?block device.*?dk0 at ld\d+.*?root on dk0.*?root file system type: ffs' +
            '.*?Enter pathname of shell.*?\n# .*?\nshell=(\d+)\r?\nchild=(\d+)\r?\nchild-ok\r?\n# /rescue/halt -pq.*?power off'
        if ($Text -cnotmatch $markers -or [int]$Matches[1] -le 1 -or [int]$Matches[2] -le 1 -or
            [int]$Matches[1] -eq [int]$Matches[2]) {
            throw "$Label missing root, prompt, distinct PIDs or poweroff"
        }
    }

    function Assert-MisaNetBsdWorkload([string]$Text, [string]$Label) {
        $markers = '(?s)root on dk0.*?root file system type: ffs.*?Enter pathname of shell.*?\n# /bin/misa-workload .*?' +
            '\nMISA memory begin\r?\nMISA memory end\r?\nMISA memory ba250d9a\r?\nMISA workload ok\r?\n# /rescue/halt -pq.*?power off'
        if ($Text -cnotmatch $markers) { throw "$Label missing memory workload, checksum or shutdown" }
    }

    function Assert-MisaNetBsdReboot([string]$Text, [string]$Label, [bool]$Second) {
        $markers = '(?s)root on dk0.*?root file system type: ffs.*?/tmp/dk0 on / type ffs \(local\)' +
            '.*?tmpfs on /tmp type tmpfs \(local\).*?\nshell=(\d+)\r?\nchild=(\d+)\r?\nchild-ok\r?\n'
        if ($Second) {
            $markers += '.*?\nMISA read\r?\nMisa NetBSD 0105\r?\nMISA verified\r?\n# /rescue/halt -pq.*?unmounting done.*?power off'
        } else {
            $markers += '.*?\nMISA saved\r?\n# /rescue/reboot -q.*?unmounting done.*?rebooting\.\.\.'
        }
        if ($Text -cnotmatch $markers -or [int]$Matches[1] -le 1 -or [int]$Matches[2] -le 1 -or
            [int]$Matches[1] -eq [int]$Matches[2]) {
            throw "$Label failed the NetBSD persistence check"
        }
    }

    $image = 'misa-rv64-sbi:0.10.5'
    $build = @('buildx','build','--platform','linux/amd64','--load','-t',$image,
               '-f','tests/rv64-sbi/Dockerfile','tests')
    if ($withDisk) {
        $seed = "$output/rootfs.img"
        $before = (Get-FileHash -LiteralPath $seed).Hash.ToLowerInvariant()
        $image = 'misa-netbsd:0.10.5'
        $build = @('buildx','build','--platform','linux/amd64','--load','-t',$image,'--target','reference','netbsd')
    }
    $native = Get-Command docker -ErrorAction SilentlyContinue
    if ($native) { docker @build } else { wsl.exe --exec docker @build }
    if ($LASTEXITCODE -ne 0) { throw 'QEMU reference image build failed' }
    if ($native) { $path = (Resolve-Path $kernel).Path }
    else {
        $path = wsl.exe --exec realpath $kernel
        if ($LASTEXITCODE -ne 0) { throw 'Cannot resolve kernel under WSL' }
    }

    # The digest fixes the ELF symbols. Trace entry to riscv_timer_intr,
    # return from its SBI TIME call and entry to hardclock, in that order.
    # The diskless kernel waits for a root device, so bound the reference run.
    $script = 'sha256sum /kernel && qemu-system-riscv64 --version; ' +
        'timeout -k 2 10 qemu-system-riscv64 -machine virt -cpu rv64,sstc=false -smp 1 -m 128M ' +
        '-display none -monitor none -serial stdio -nic none -kernel /kernel ' +
        '-bios /usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin ' +
        '-d exec -dfilter 0xffffffc00000e2cc+2,0xffffffc00000e312+2,0xffffffc000266edc+2 ' +
        '-D /dev/shm/trace || test $? = 124; echo; grep -m 6 ^Trace /dev/shm/trace'
    $qemu = @('run','--rm','--read-only','--network','none','--mount',
              "type=bind,source=$path,target=/kernel,readonly",$image,'sh','-ec',$script)
    if ($withDisk) {
        if ($native) { $disk = (Resolve-Path $seed).Path }
        else { $disk = wsl.exe --exec realpath $seed }
        $qemu = @('run','--rm','--read-only','--network','none','--tmpfs','/var/tmp','--mount',
                  "type=bind,source=$path,target=/kernel,readonly",'--mount',
                  "type=bind,source=$disk,target=/rootfs.img,readonly",$image)
        if ($Bench) { $qemu += @('python3','-u','/reference.py','--bench') }
        if ($Reboot) { $qemu += @('python3','-u','/reference.py','--reboot') }
    }
    if ($native) { $lines = docker @qemu } else { $lines = wsl.exe --exec docker @qemu }
    $code = $LASTEXITCODE
    $lines | Set-Content -Encoding utf8 -LiteralPath "$run/qemu.log"
    $text = $lines -join [Environment]::NewLine
    if ($code -ne 0 -or $lines -cnotcontains "$hash  /kernel" -or
        $text -notmatch 'QEMU emulator version 10\.0\.13 ' -or $text -notmatch 'OpenSBI v1\.6\b' -or
        $text -notmatch 'Domain0 Boot HART\s+: 0\b' -or $text -notmatch 'Domain0 Next Mode\s+: S-mode' -or
        $text -notmatch 'Domain0 Next Address\s+: 0x0000000080200000' -or
        $text -notmatch 'Domain0 Next Arg1\s+: 0x0000000087e00000' -or
        (!$withDisk -and $text -notmatch '(?s)/ffffffc00000e2cc/[^\r\n]* riscv_timer_intr.*?/ffffffc00000e312/[^\r\n]* riscv_timer_intr.*?/ffffffc000266edc/[^\r\n]* hardclock')) {
        throw "QEMU reference failed. See $run/qemu.log"
    }
    Assert-MisaNetBsdConsole $text 'QEMU'
    if ($withDisk -and $lines -cnotcontains "$before  /rootfs.img") { throw 'QEMU used the wrong disk' }
    if ($Bench) {
        Assert-MisaNetBsdWorkload $text 'QEMU'
        Write-Output 'QEMU memory checksum and shutdown passed'
        $results = 'target/misa-bench/netbsd'
        $command = @('netbsd', $kernel, '--disk', $seed, '--bench', '--quick')
        $variants = @('')
        if ($CompareCache) {
            $command += '--compare-cache'
            $results += '/compare-cache'
            $variants = @('/classic','/large','/reuse')
        }
        $results += '/quick'
        cargo run --locked --release -- @command
        if ($LASTEXITCODE) { throw "NetBSD comparison failed. See $results/logs" }
        if ((Get-FileHash -LiteralPath $seed).Hash -ne $before) { throw 'Modified the NetBSD seed' }
        $digest = $null
        foreach ($round in 0..3) {
            foreach ($backend in 'shadow','tlb64','tlb256','tlb1024') {
                foreach ($variant in $variants) {
                    $serial = "$results/logs/$round/$backend$variant/serial.log"
                    $text = Get-Content -Raw -LiteralPath $serial
                    Assert-MisaNetBsdConsole $text $serial
                    Assert-MisaNetBsdWorkload $text $serial
                    $actual = (Get-FileHash -LiteralPath $serial).Hash
                    if ($digest -and $actual -ne $digest) { throw "$serial mismatch" }
                    $digest = $actual
                }
            }
        }
        $samples = Import-Csv "$results/samples.csv"
        if ($samples.Count -ne (24 * $variants.Count) -or
            (Import-Csv "$results/summary.csv").Count -ne (8 * $variants.Count)) {
            throw 'Incomplete quick comparison'
        }
        if ($CompareCache) {
            foreach ($sample in $samples) {
                if ($sample.cache -eq 'reuse') {
                    if ($sample.phase -eq 'boot' -and [long]$sample.l2_hits -le 0) { throw 'No reuse during boot' }
                } elseif ([long]$sample.l2_probes -ne 0) { throw 'Unexpected L2 probe in control' }
            }
        }
        Write-Output "NetBSD comparison passed. See $results and $run/qemu.log"
        return
    } elseif ($Reboot) {
        $boots = $text -split '(?=NetBSD start)'
        if ($boots.Count -ne 3) { throw "Expected two QEMU boots. See $run/qemu.log" }
        Assert-MisaNetBsdConsole $boots[2] 'QEMU second boot'
        Assert-MisaNetBsdReboot $boots[1] 'QEMU first boot' $false
        Assert-MisaNetBsdReboot $boots[2] 'QEMU second boot' $true
        Write-Output 'QEMU file write, reboot, readback and shutdown passed'
        $command = @('netbsd',$kernel,'--disk',$seed,'--smoke')
        $diagnostics = $output
    } elseif ($Shell) {
        Assert-MisaNetBsdShell $text 'QEMU'
        Write-Output 'QEMU shell, child and shutdown passed'
        $command = @('netbsd',$kernel,'--disk',$seed,'--smoke','--disposable')
        $diagnostics = $output
    } else {
        Write-Output 'QEMU handoff, console and timer passed'
        $command = @('run-s',$kernel,'--machine','rv64-sbi','--stop-after-timer')
        $diagnostics = 'target/misa-rv64-sbi'
    }

    cargo build --locked --release
    if ($LASTEXITCODE -ne 0) { throw 'Misa build failed' }
    function Assert-MisaNetBsdTimer([string]$state, [string]$backend, [string]$label) {
        # riscv_timer_intr is [0xffffffc00000e2cc, 0xffffffc00000e33e)
        # in the verified, unstripped ELF. Check the saved caller, since the
        # ECALL itself is in the shared sbi_set_timer wrapper.
        if ($state -notmatch "^$backend\s+Timer handled .*sv39_fetch=true ticks=\d+ idle_ticks=\d+ timer_interrupts=1\b" -or
            !$state.Contains('entry=0x0000000080200000 hart=0 dtb=0x0000000087e00000') -or
            $state -notmatch 'uart_bytes=[1-9]\d* uart_accesses=[1-9]\d* plic_accesses=[1-9]\d*' -or
            $state -notmatch 'interrupted=(0x[0-9a-f]+) fired=(\d+) rearm_ra=0x([0-9a-f]+) rearmed_at=(\d+) deadline=(\d+) return_pc=(0x[0-9a-f]+)') {
            throw "$label incomplete timer or device evidence"
        }
        $caller = [Convert]::ToUInt64($Matches[3],16)
        if ($Matches[1] -ne $Matches[6] -or [uint64]$Matches[2] -gt [uint64]$Matches[4] -or
            [uint64]$Matches[4] -ge [uint64]$Matches[5] -or [uint64]$Matches[5] -eq [uint64]::MaxValue -or
            $caller -lt [Convert]::ToUInt64('ffffffc00000e2cc',16) -or
            $caller -ge [Convert]::ToUInt64('ffffffc00000e33e',16)) {
            throw "$label wrong handler, deadline or return PC"
        }
    }

    $boots = @('')
    if ($Reboot) { $boots += '/boot-2' }
    $digests = @{}
    $states = @{}
    foreach ($round in 1,2) {
        $dir = "$run/$round"
        New-Item -ItemType Directory -Path $dir | Out-Null
        $started = [DateTime]::UtcNow
        & target/release/misa.exe @command --backend all > "$dir/misa.log"
        $code = $LASTEXITCODE
        foreach ($backend in 'shadow','tlb64','tlb256','tlb1024') {
            foreach ($boot in $boots) {
                $source = "$diagnostics/$backend$boot"
                # Keep fresh diagnostics even when a later backend fails.
                $status = Get-Item -LiteralPath "$source/status.txt" -ErrorAction SilentlyContinue
                if ($status -and $status.LastWriteTimeUtc -ge $started) {
                    $dest = "$dir/$backend$boot"
                    New-Item -ItemType Directory -Path $dest | Out-Null
                    Copy-Item -LiteralPath "$source/status.txt","$source/serial.log" -Destination $dest
                }
            }
        }
        if ($withDisk -and (Get-FileHash -LiteralPath $seed).Hash -ne $before) { throw 'Modified the NetBSD seed' }
        if ($code -ne 0) { throw "Misa failed. See $dir/misa.log" }
        foreach ($backend in 'shadow','tlb64','tlb256','tlb1024') {
            foreach ($boot in $boots) {
                $label = "$dir/$backend$boot"
                $serial = Get-Content -Raw -LiteralPath "$label/serial.log"
                $state = Get-Content -Raw -LiteralPath "$label/status.txt"
                Assert-MisaNetBsdConsole $serial $label
                if ($withDisk) {
                    $reason = 'Shutdown'
                    if ($Reboot) {
                        Assert-MisaNetBsdReboot $serial $label ([bool]$boot)
                        if (!$boot) { $reason = 'Reboot' }
                        if ($state -notmatch ' writes=[1-9]\d* disk_flushes=[1-9]\d*') { throw "$label missing writes or flushes" }
                    } else { Assert-MisaNetBsdShell $serial $label }
                    if ($state -notmatch "^$backend $reason .*timer_interrupts=[1-9]\d* external_interrupts=[1-9]\d* .*rx_bytes=[1-9]\d* reads=[1-9]\d* errors=0\b" -or
                        !$serial.Contains('virtio0: interrupting on plic0 irq 1')) { throw "$label missing device evidence" }
                } else {
                    Assert-MisaNetBsdTimer $state $backend $label
                }
                $actual = (Get-FileHash -LiteralPath "$label/serial.log").Hash
                if ($digests[$boot] -and $actual -ne $digests[$boot]) { throw "$label serial mismatch" }
                if ($round -eq 2 -and $state -cne $states["$backend$boot"]) { throw "$label repeat mismatch" }
                $digests[$boot] = $actual
                $states["$backend$boot"] = $state
                Write-Output "$round $($state.Split([char]10)[0])"
            }
        }
    }
    Write-Output "NetBSD 11.1 passed. Logs in $run"
} finally {
    Pop-Location
}
