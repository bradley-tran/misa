param([switch]$Rebuild, [ValidateSet('rv32','arm')][string]$Arch = 'rv32')

$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $output = 'target/misa-linux'
    $arguments = @('buildx', 'build', '--platform', 'linux/amd64')
    $cache = 'target/misa-sources'
    $archive = 'buildroot-2025.02.21.tar.xz'
    New-Item -ItemType Directory -Force -Path $cache | Out-Null
    if (!(Test-Path -LiteralPath "$cache/$archive")) {
        curl.exe --fail --location --retry 4 --output "$cache/$archive.part" "https://buildroot.org/downloads/$archive"
        if ($LASTEXITCODE -ne 0) { throw 'Buildroot download failed' }
        Rename-Item -LiteralPath "$cache/$archive.part" -NewName $archive
    }
    $arguments += @('--build-context', "archives=$cache")
    if ($Arch -eq 'arm') {
        $output += '/arm'
        $arguments += @('--target', 'arm-artifacts', '--build-arg', 'USER_CONFIG=arm-buildroot.config')
        if ($Rebuild) { $arguments += @('--no-cache-filter', 'busybox,arm-kernel,arm-disk,arm-benchmark') }
    } else {
        if ($Rebuild) { $arguments += @('--no-cache-filter', 'busybox,kernel,disk') }
    }
    $arguments += @('--output', "type=local,dest=$output", 'linux')
    if (Get-Command docker -ErrorAction SilentlyContinue) {
        docker @arguments
    } else {
        wsl.exe --exec docker @arguments
    }
    if ($LASTEXITCODE -ne 0) { throw 'Linux image build failed' }
    Get-Content "$output/SHA256SUMS"
} finally {
    Pop-Location
}
