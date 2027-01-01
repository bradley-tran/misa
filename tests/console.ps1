# Share real console keystrokes only inside a private worker process.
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
    [DllImport("kernel32.dll")] static extern bool GetConsoleMode(IntPtr handle, out uint mode);
    public static uint Mode(int handle) {
        uint mode;
        if (!GetConsoleMode(GetStdHandle(handle), out mode))
            throw new Exception("Cannot read console mode");
        return mode;
    }
    public static void CheckConsole() {
        if (GetConsoleProcessList(new uint[2], 2) != 1)
            throw new Exception("The keyboard test requires its own private Windows console");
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

function Wait-MisaText([string]$pattern) {
    $limit = [DateTime]::UtcNow.AddSeconds(90)
    while (!$guest.HasExited -and [DateTime]::UtcNow -lt $limit) {
        if (!(Test-Path -LiteralPath $script:serial)) { Start-Sleep -Milliseconds 50; continue }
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
