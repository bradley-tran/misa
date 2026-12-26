$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $arguments = @('buildx', 'build', '--platform', 'linux/amd64',
        '--output', 'type=local,dest=target/misa-linux', 'linux')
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
