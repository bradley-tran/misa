# Drive --shell in a private Windows console. Prepare the seed with build.ps1.
param([switch]$Worker)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $root
if (!$Worker) {
    cargo build --locked --release
    if ($LASTEXITCODE) { throw 'Release build failed' }
    $run = Join-Path $root ("target\misa-netbsd\console-{0}" -f [guid]::NewGuid())
    New-Item -ItemType Directory -Path $run | Out-Null
    $previous = $env:MISA_CONSOLE_TEST
    $env:MISA_CONSOLE_TEST = $run
    try {
        $argsList = "-NoProfile -NonInteractive -File " + '"' + $PSCommandPath + '" -Worker'
        $process = Start-Process powershell.exe -ArgumentList $argsList -WindowStyle Hidden -PassThru -Wait
        if ($process.ExitCode) {
            Get-Content -LiteralPath "$run\failure.txt" -ErrorAction SilentlyContinue
            throw "NetBSD console check failed. See $run"
        }
        Write-Host "NetBSD interactive input, shutdown, cancellation and mode restoration passed. Logs in $run"
    } finally {
        $env:MISA_CONSOLE_TEST = $previous
    }
    return
}

$run = $env:MISA_CONSOLE_TEST
if (!$run -or !(Test-Path -LiteralPath $run -PathType Container)) { throw 'Missing test directory' }
try {
    . "$root/tests/console.ps1"
    $kernel = "$root\target\misa-netbsd\netbsd-GENERIC64"
    $seed = "$root\target\misa-netbsd\rootfs.img"
    $hash = (Get-FileHash -LiteralPath $seed).Hash
    foreach ($case in 'shutdown','cancel') {
        $dir = New-Item -ItemType Directory -Path "$run\$case"
        $script:serial = "$dir\target\misa-netbsd\shadow\serial.log"
        $start = [Diagnostics.ProcessStartInfo]::new("$root\target\release\misa.exe",
            "netbsd ""$kernel"" --disk ""$seed"" --shell")
        $start.WorkingDirectory = $dir.FullName
        $start.UseShellExecute = $false
        $start.RedirectStandardError = $true
        $beforeIn = [MisaKeys]::Mode(-10)
        $beforeOut = [MisaKeys]::Mode(-11)
        $guest = [Diagnostics.Process]::Start($start)
        try {
            Wait-MisaText 'RETURN for /rescue/sh: '
            [MisaKeys]::Send([string][char]13)
            Wait-MisaText '(?m)^# '
            [MisaKeys]::Send('echo live=$$' + [char]13)
            Wait-MisaText '(?m)^live=\d+\r?\n# '
            if ($case -eq 'cancel') { [MisaKeys]::Send([string][char]29) }
            else { [MisaKeys]::Send('/rescue/halt -pq' + [char]13) }
            if (!$guest.WaitForExit(60000)) { throw "Timeout during $case" }
            $exitCode = $guest.ExitCode
        } finally {
            if (!$guest.HasExited) { $guest.Kill(); $guest.WaitForExit() }
            $stderr = $guest.StandardError.ReadToEnd()
            $stderr | Out-File "$dir\stderr.txt"
            $guest.Dispose()
        }
        if ([MisaKeys]::Mode(-10) -ne $beforeIn -or [MisaKeys]::Mode(-11) -ne $beforeOut) {
            throw "Console mode changed during $case"
        }
        if ($case -eq 'cancel') {
            if (!$exitCode -or !$stderr.Contains('shell cancelled by host')) { throw 'Missing cancellation' }
        } elseif ($exitCode -or !([IO.File]::ReadAllText($serial)).Contains('power off...')) {
            throw 'Missing guest poweroff'
        }
        if ((Get-FileHash -LiteralPath $seed).Hash -ne $hash) { throw 'Seed changed' }
    }
} catch {
    $_ | Out-String | Out-File "$run\failure.txt"
    exit 1
}
