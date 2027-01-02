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
        Write-Host "NetBSD reboot, cross-process persistence, rollback, disposable shell and console restoration passed. Logs in $run"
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
    $managed = New-Item -ItemType Directory -Path "$run\managed"
    $disk = "$managed\.misa\netbsd\rootfs.img"
    function Wait-MisaWritablePrompt {
        Wait-MisaText '(?m)^/tmp/dk0 on / type ffs \(local\)\r?\ntmpfs on /tmp type tmpfs \(local\)\r?\n# '
    }
    function Send-MisaCommand([string]$Command) {
        [MisaKeys]::Send($Command + [char]13)
    }
    foreach ($case in 'persist','reopen','rollback','shutdown','cancel') {
        $backend = 'shadow'
        $dir = $managed
        $options = ''
        if ($case -in 'shutdown','cancel') {
            $dir = New-Item -ItemType Directory -Path "$run\$case"
            $options = "--disposable --disk ""$seed"""
        } elseif ($case -eq 'reopen') {
            $backend = 'tlb256'
            $options = '--disk absent.img'
        } elseif ($case -eq 'rollback') {
            $backend = 'tlb64'
            $saved = (Get-FileHash -LiteralPath $disk).Hash
        }
        $logs = "$dir\target\misa-netbsd\$backend"
        $script:serial = "$logs\serial.log"
        $start = [Diagnostics.ProcessStartInfo]::new("$root\target\release\misa.exe",
            "netbsd ""$kernel"" --shell --backend $backend $options")
        $start.WorkingDirectory = $dir.FullName
        $start.UseShellExecute = $false
        $start.RedirectStandardError = $true
        $beforeIn = [MisaKeys]::Mode(-10)
        $beforeOut = [MisaKeys]::Mode(-11)
        $guest = [Diagnostics.Process]::Start($start)
        try {
            if ($case -eq 'persist') {
                Wait-MisaWritablePrompt
                Send-MisaCommand 'echo hello >/greeting && echo tmp >/tmp/note && reboot -q'
                $script:serial = "$logs\boot-2\serial.log"
                Wait-MisaWritablePrompt
                Send-MisaCommand 'test ! -e /tmp/note && cat /greeting'
                Wait-MisaText '(?m)^hello\r?\n# '
                if (!(Test-Path -LiteralPath $disk)) { throw 'Missing managed image' }
                $other = [Diagnostics.Process]::Start($start)
                try {
                    if (!$other.WaitForExit(10000) -or !$other.ExitCode -or
                        !$other.StandardError.ReadToEnd().Contains('cannot lock NetBSD disk')) {
                        throw 'Concurrent session did not fail at the lock'
                    }
                } finally {
                    if (!$other.HasExited) { $other.Kill(); $other.WaitForExit() }
                    $other.Dispose()
                }
                Send-MisaCommand 'echo second >/greeting && reboot -q'
                $script:serial = "$logs\boot-3\serial.log"
                Wait-MisaWritablePrompt
                Send-MisaCommand 'cat /greeting && echo shadow >/greeting'
                Wait-MisaText '(?m)^second\r?\n# '
            } elseif ($case -eq 'reopen') {
                Wait-MisaWritablePrompt
                Send-MisaCommand 'cat /greeting && echo tlb256 >/greeting'
                Wait-MisaText '(?m)^shadow\r?\n# '
            } elseif ($case -eq 'rollback') {
                Wait-MisaWritablePrompt
                Send-MisaCommand 'cat /greeting && echo committed >/greeting && reboot -q'
                Wait-MisaText '(?m)^tlb256\r?\n'
                $script:serial = "$logs\boot-2\serial.log"
                Wait-MisaWritablePrompt
                $afterReboot = (Get-FileHash -LiteralPath $disk).Hash
                if ($saved -eq $afterReboot) { throw 'Reboot did not publish the new image' }
                Send-MisaCommand 'cat /greeting && echo abandoned >/greeting && sync && cat /greeting'
                Wait-MisaText '(?m)^committed\r?\nabandoned\r?\n# '
            } else {
                Wait-MisaText 'RETURN for /rescue/sh: '
                Send-MisaCommand ''
                Wait-MisaText '(?m)^# '
                Send-MisaCommand 'echo live=$$'
                Wait-MisaText '(?m)^live=\d+\r?\n# '
            }
            if ($case -in 'cancel','rollback') { [MisaKeys]::Send([string][char]29) }
            else { Send-MisaCommand '/rescue/halt -pq' }
            if (!$guest.WaitForExit(60000)) { throw "Timeout during $case" }
            $exitCode = $guest.ExitCode
        } finally {
            if (!$guest.HasExited) { $guest.Kill(); $guest.WaitForExit() }
            $stderr = $guest.StandardError.ReadToEnd()
            $stderr | Out-File "$dir\$case-stderr.txt"
            $guest.Dispose()
        }
        if ([MisaKeys]::Mode(-10) -ne $beforeIn -or [MisaKeys]::Mode(-11) -ne $beforeOut) {
            throw "Console mode changed during $case"
        }
        if ($case -in 'cancel','rollback') {
            if (!$exitCode -or !$stderr.Contains('shell cancelled by host')) { throw 'Missing cancellation' }
        } elseif ($exitCode -or !([IO.File]::ReadAllText($serial)).Contains('power off...')) {
            throw 'Missing guest poweroff'
        }
        if ($case -eq 'rollback' -and (Get-FileHash -LiteralPath $disk).Hash -ne $afterReboot) {
            throw 'Cancelled boot modified the last saved image'
        }
        if ($case -in 'cancel','shutdown' -and (Test-Path -LiteralPath "$dir\.misa")) {
            throw 'Disposable session touched the managed directory'
        }
        if ((Get-FileHash -LiteralPath $seed).Hash -ne $hash) { throw 'Seed changed' }
    }
} catch {
    $_ | Out-String | Out-File "$run\failure.txt"
    exit 1
}
