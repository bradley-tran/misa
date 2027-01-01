# Boot the same unmodified, diskless kernel on QEMU virt and all Misa backends.
$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $output = 'target/misa-netbsd'
    $kernel = "$output/netbsd-GENERIC64"
    $url = 'https://cdn.netbsd.org/pub/NetBSD/NetBSD-11.1/riscv-riscv64/binary/kernel/netbsd-GENERIC64.gz'
    $archiveHash = '6bdf1bd553071b26dd8dc6259e6b80c8e7c940d9d1ede69375a8a616df2c9b7ad14f72c906f13e40ee5f77e817611e81120f33ad8b337632d63079d283d227d5'
    $hash = '5eaf8e79972b830e740a4de1e22f09a3e8ccfa5d2a941edc5e9570dfe2319d9a'
    $run = "$output/smoke/$(Get-Date -Format 'yyyyMMdd-HHmmss-fff')"
    New-Item -ItemType Directory -Path $run -Force | Out-Null
    if (!(Test-Path -LiteralPath "$kernel.gz")) {
        curl.exe --fail --location --retry 4 --output "$kernel.gz.part" $url
        if ($LASTEXITCODE -ne 0) { throw 'Kernel download failed' }
        if ((Get-FileHash -Algorithm SHA512 -LiteralPath "$kernel.gz.part").Hash -ne $archiveHash) {
            throw 'Downloaded kernel failed SHA-512 verification'
        }
        Move-Item -LiteralPath "$kernel.gz.part" -Destination "$kernel.gz"
    }
    if ((Get-FileHash -Algorithm SHA512 -LiteralPath "$kernel.gz").Hash -ne $archiveHash) {
        throw "Unexpected $kernel.gz. Remove the invalid archive before retrying."
    }
    $archive = [IO.File]::OpenRead((Resolve-Path "$kernel.gz").Path)
    try {
        $gzip = [IO.Compression.GZipStream]::new($archive, [IO.Compression.CompressionMode]::Decompress)
        try {
            $elf = [IO.File]::Create((Join-Path $PWD $kernel))
            try { $gzip.CopyTo($elf) } finally { $elf.Dispose() }
        } finally { $gzip.Dispose() }
    } finally { $archive.Dispose() }
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $kernel).Hash -ne $hash) {
        throw 'Unexpected uncompressed kernel'
    }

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

    $image = 'misa-rv64-sbi:0.10.1'
    $build = @('buildx','build','--platform','linux/amd64','--load','-t',$image,
               '-f','tests/rv64-sbi/Dockerfile','tests')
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
    if ($native) { $lines = docker @qemu } else { $lines = wsl.exe --exec docker @qemu }
    $code = $LASTEXITCODE
    $lines | Set-Content -Encoding utf8 -LiteralPath "$run/qemu.log"
    $text = $lines -join [Environment]::NewLine
    if ($code -ne 0 -or $lines -cnotcontains "$hash  /kernel" -or
        $text -notmatch 'QEMU emulator version 10\.0\.13 ' -or $text -notmatch 'OpenSBI v1\.6\b' -or
        $text -notmatch 'Domain0 Boot HART\s+: 0\b' -or $text -notmatch 'Domain0 Next Mode\s+: S-mode' -or
        $text -notmatch 'Domain0 Next Address\s+: 0x0000000080200000' -or
        $text -notmatch 'Domain0 Next Arg1\s+: 0x0000000087e00000' -or
        $text -notmatch '(?s)/ffffffc00000e2cc/[^\r\n]* riscv_timer_intr.*?/ffffffc00000e312/[^\r\n]* riscv_timer_intr.*?/ffffffc000266edc/[^\r\n]* hardclock') {
        throw "QEMU handoff or timer trace failed. See $run/qemu.log"
    }
    Assert-MisaNetBsdConsole $text 'QEMU'
    Write-Output 'QEMU handoff, console and timer passed'

    cargo build --locked --release
    if ($LASTEXITCODE -ne 0) { throw 'Misa build failed' }
    # riscv_timer_intr is [0xffffffc00000e2cc, 0xffffffc00000e33e)
    # in the verified, unstripped ELF. Check the saved caller, since the
    # ECALL itself is in the shared sbi_set_timer wrapper.
    $digest = $null
    $states = @{}
    foreach ($round in 1,2) {
        $dir = "$run/$round"
        New-Item -ItemType Directory -Path $dir | Out-Null
        $started = [DateTime]::UtcNow
        & target/release/misa.exe run-s $kernel --machine rv64-sbi --stop-after-timer --backend all > "$dir/misa.log"
        $code = $LASTEXITCODE
        foreach ($backend in 'shadow','tlb64','tlb256','tlb1024') {
            $source = "target/misa-rv64-sbi/$backend"
            # Keep fresh diagnostics even when a later backend fails.
            $status = Get-Item -LiteralPath "$source/status.txt" -ErrorAction SilentlyContinue
            if ($status -and $status.LastWriteTimeUtc -ge $started) {
                $dest = "$dir/$backend"
                New-Item -ItemType Directory -Path $dest | Out-Null
                Copy-Item -LiteralPath "$source/status.txt","$source/serial.log" -Destination $dest
            }
        }
        if ($code -ne 0) { throw "Misa failed. See $dir/misa.log" }
        foreach ($backend in 'shadow','tlb64','tlb256','tlb1024') {
            $label = "$dir/$backend"
            $serial = Get-Content -Raw -LiteralPath "$label/serial.log"
            $state = Get-Content -Raw -LiteralPath "$label/status.txt"
            Assert-MisaNetBsdConsole $serial $label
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
            $actual = (Get-FileHash -LiteralPath "$label/serial.log").Hash
            if ($digest -and $actual -ne $digest) { throw "$label serial mismatch" }
            if ($round -eq 2 -and $state -cne $states[$backend]) { throw "$label repeat mismatch" }
            $digest = $actual
            $states[$backend] = $state
            Write-Output "$round $($state.Split([char]10)[0])"
        }
    }
    Write-Output "NetBSD 11.1 passed. Logs in $run"
} finally {
    Pop-Location
}
