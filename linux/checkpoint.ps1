# Exercise the real Windows console and F12 across independent processes.
param([ValidateSet('rv32','arm')][string]$Arch = 'rv32', [switch]$Worker)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $root
if (!$Worker) {
    cargo build --locked --release
    if ($LASTEXITCODE) { throw 'Release build failed' }
    $run = Join-Path $root ("target\misa-linux\checkpoint-smoke-{0}-{1}" -f $Arch,[guid]::NewGuid())
    New-Item -ItemType Directory -Path $run | Out-Null
    $previousRun = $env:MISA_CONSOLE_TEST
    $env:MISA_CONSOLE_TEST = $run
    try {
        $argsList = "-NoProfile -NonInteractive -File " + '"' + $PSCommandPath + '"' + " -Arch $Arch -Worker"
        $workerProcess = Start-Process powershell.exe -ArgumentList $argsList -WindowStyle Hidden -PassThru -Wait
        if ($workerProcess.ExitCode) {
            Get-Content -LiteralPath "$run\failure.txt" -ErrorAction SilentlyContinue
            throw "Checkpoint smoke failed. See $run"
        }
        Write-Host "$Arch F12, retry, independent resumes, second save and reboot passed. Logs in $run"
    } finally {
        $env:MISA_CONSOLE_TEST = $previousRun
    }
    return
}

$run = $env:MISA_CONSOLE_TEST
if (!$run -or !(Test-Path -LiteralPath $run -PathType Container)) { throw 'Missing test directory' }
try {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class MisaKeys {
    [StructLayout(LayoutKind.Explicit, Size=20)]
    struct Record {
        [FieldOffset(0)] public ushort type;
        [FieldOffset(4)] public int down;
        [FieldOffset(8)] public ushort repeat;
        [FieldOffset(10)] public ushort vk;
        [FieldOffset(14)] public ushort code;
    }
    [DllImport("kernel32.dll")] static extern IntPtr GetStdHandle(int n);
    [DllImport("kernel32.dll")] static extern uint GetConsoleProcessList([Out] uint[] ids, uint count);
    [DllImport("kernel32.dll")] static extern bool WriteConsoleInputW(IntPtr h, Record[] keys, uint count, out uint written);
    public static void CheckConsole() {
        if (GetConsoleProcessList(new uint[2], 2) != 1)
            throw new Exception("The checkpoint test requires its own private Windows console");
    }
    public static void Send(string text) {
        var keys = new Record[text.Length];
        for (int i=0; i<keys.Length; ++i) {
            keys[i].type=1; keys[i].down=1; keys[i].repeat=1;
            if (text[i]==0) keys[i].vk=0x7b;
            else keys[i].code=text[i];
        }
        uint n;
        if (!WriteConsoleInputW(GetStdHandle(-10),keys,(uint)keys.Length,out n) || n!=keys.Length)
            throw new Exception("Could not write console input");
    }
}
'@
    [MisaKeys]::CheckConsole()
    $image = Join-Path $root 'target\misa-linux\Image'
    if ($Arch -eq 'arm') { $image = Join-Path $root 'target\misa-linux\arm\Image' }
    $one = Join-Path $run 'one.misa'
    $two = Join-Path $run 'two.misa'
    $f12 = [string][char]0

    function Wait-MisaText([string]$pattern) {
        $limit = [DateTime]::UtcNow.AddSeconds(90)
        while (!$guest.HasExited -and [DateTime]::UtcNow -lt $limit) {
            $stream = [IO.File]::Open($script:serial, 'Open', 'Read', 'ReadWrite')
            $reader = [IO.StreamReader]::new($stream)
            try {
                if ($reader.ReadToEnd() -match $pattern) { return }
            } finally {
                $reader.Dispose()
            }
            Start-Sleep -Milliseconds 50
        }
        throw "Guest failed to print $pattern"
    }

    function Invoke-MisaSession([string]$arguments, [scriptblock]$actions) {
        $start = [Diagnostics.ProcessStartInfo]::new("$root\target\release\misa.exe","linux $arguments")
        $start.WorkingDirectory = $run
        $start.UseShellExecute = $false
        $start.RedirectStandardError = $true
        $guest = [Diagnostics.Process]::Start($start)
        $script:serial = $null
        try {
            $limit = [DateTime]::UtcNow.AddSeconds(60)
            while (!$guest.HasExited -and [DateTime]::UtcNow -lt $limit) {
                $log = Get-ChildItem "$run\target\misa-linux\checkpoints\$($guest.Id)-*.log" -ErrorAction SilentlyContinue | Select-Object -First 1
                if ($log) { $script:serial = $log.FullName; break }
                Start-Sleep -Milliseconds 50
            }
            if (!$script:serial) { throw 'Missing session log' }
            & $actions
            if (!$guest.WaitForExit(60000) -or $guest.ExitCode) { throw "Failed session $arguments" }
        } finally {
            if (!$guest.HasExited) { $guest.Kill(); $guest.WaitForExit() }
            $guest.StandardError.ReadToEnd() | Out-File "$run\$($guest.Id).txt"
            $guest.Dispose()
        }
    }

    # A new working directory exercises seed fallback and leaves the user's disk alone.
    Invoke-MisaSession "--arch $Arch ""$image"" --backend tlb256 --save one.misa" {
        Wait-MisaText 'misa# '
        [MisaKeys]::Send("echo memory >/tmp/note && echo first >/root/note && sync && echo ready-ok" + [char]13)
        Wait-MisaText '(?m)^ready-ok\r?$'
        # A competing writer wins after preflight. Preserve its file and retry in the same shell.
        $competitor = [IO.File]::Open($one,'CreateNew','Write','None')
        try {
            $bytes = [Text.Encoding]::ASCII.GetBytes('occupied')
            $competitor.Write($bytes,0,$bytes.Length)
        } finally {
            $competitor.Dispose()
        }
        [MisaKeys]::Send($f12)
        Start-Sleep -Milliseconds 500
        [MisaKeys]::Send("echo retry-ok" + [char]13)
        Wait-MisaText '(?m)^retry-ok\r?$'
        if ([IO.File]::ReadAllText($one) -ne 'occupied') { throw 'Replaced existing file' }
        Remove-Item -LiteralPath $one
        [MisaKeys]::Send($f12)
    }
    $hash = (Get-FileHash -LiteralPath $one).Hash
    $verify = 'test "$(cat /tmp/note)" = memory && test "$(cat /root/note)" = first'
    Invoke-MisaSession '--resume one.misa --save two.misa' {
        [MisaKeys]::Send("$verify && echo second >/root/note && echo branch-ok" + [char]13)
        Wait-MisaText '(?m)^branch-ok\r?$'
        [MisaKeys]::Send($f12)
    }
    Invoke-MisaSession '--resume one.misa' {
        [MisaKeys]::Send("$verify && echo original-ok" + [char]13)
        Wait-MisaText '(?m)^original-ok\r?$'
        [MisaKeys]::Send("exec poweroff" + [char]13)
    }
    Invoke-MisaSession '--resume two.misa' {
        [MisaKeys]::Send("reboot" + [char]13)
        Wait-MisaText '(?s)MISA root clean.*MISA init pid=1.*misa# '
        [MisaKeys]::Send('test ! -e /tmp/note && test "$(cat /root/note)" = second && echo reboot-ok' + [char]13)
        Wait-MisaText '(?m)^reboot-ok\r?$'
        [MisaKeys]::Send("exec poweroff" + [char]13)
    }
    if ($hash -ne (Get-FileHash -LiteralPath $one).Hash) { throw 'Source snapshot changed' }
    Remove-Item -LiteralPath $one,$two
} catch {
    $_ | Out-String | Out-File "$run\failure.txt"
    exit 1
}
