param([switch]$Rebuild)

$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $cache = 'target/misa-sources'
    $archive = 'buildroot-2025.02.21.tar.xz'
    New-Item -ItemType Directory -Force -Path $cache | Out-Null
    if (!(Test-Path -LiteralPath "$cache/$archive")) {
        curl.exe --fail --location --retry 4 --output "$cache/$archive.part" "https://buildroot.org/downloads/$archive"
        if ($LASTEXITCODE -ne 0) { throw 'Buildroot download failed' }
        Rename-Item -LiteralPath "$cache/$archive.part" -NewName $archive
    }
    $arguments = @('buildx', 'build', '--platform', 'linux/amd64',
        '--build-context', "archives=$cache",
        '--output', 'type=local,dest=target/misa-linux')
    if ($Rebuild) { $arguments += @('--no-cache-filter', 'busybox,kernel,disk') }
    $arguments += 'linux'
    if (Get-Command docker -ErrorAction SilentlyContinue) {
        docker @arguments
    } else {
        wsl.exe --exec docker @arguments
    }
    if ($LASTEXITCODE -ne 0) { throw 'Linux image build failed' }
    Get-Content target/misa-linux/SHA256SUMS
} finally {
    Pop-Location
}
