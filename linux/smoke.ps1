# Run after build.ps1. Each invocation keeps its own eight guest transcripts.
$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $output = 'target/misa-linux'
    $image = "$output/Image"
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $image).Hash
    if ($hash -ne '7cfa33042f6d99b6bb9c132b79ed1f986fc8ce57f2ca7e9b1fe1a59b8b91153a') {
        throw 'Unexpected kernel image. Rebuild with linux/build.ps1.'
    }

    cargo test --locked --release -- --ignored reference::whp::linux::
    if ($LASTEXITCODE -ne 0) { throw 'WHP timer tests failed' }

    $run = "$output/smoke/$(Get-Date -Format 'yyyyMMdd-HHmmss-fff')"
    $failed = @()
    foreach ($attempt in 1, 2) {
        cargo run --locked --release -- linux $image --smoke --ram 128 --backend all
        if ($LASTEXITCODE -ne 0) { $failed += "round $attempt" }
        foreach ($backend in 'shadow', 'tlb64', 'tlb256', 'tlb1024') {
            $dir = "$run/$attempt/$backend"
            New-Item -ItemType Directory -Path $dir -Force | Out-Null
            Copy-Item -LiteralPath "$output/$backend/status.txt","$output/$backend/serial.log" -Destination $dir
            $status = Get-Content -LiteralPath "$dir/status.txt" -Raw
            $serial = Get-Content -LiteralPath "$dir/serial.log" -Raw
            if (!$status -or !$serial -or !$status.StartsWith("PASS`n") -or
                !$status.Contains('mode=Smoke stage=Shutdown') -or
                !$serial.Contains('MISA init pid=1') -or
                $serial.Contains('Kernel panic')) {
                $failed += "$attempt/$backend"
            }
        }
    }
    if ($failed.Count) { throw "Linux smoke failed ($($failed -join ', ')). See $run." }
    Write-Host "All eight Linux shell sessions passed. Logs in $run."
} finally {
    Pop-Location
}
