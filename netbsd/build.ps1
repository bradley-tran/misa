# Prepare the stock ELF and reproducible rescue disk independently of Cargo.
param([switch]$KernelOnly, [switch]$Rebuild)
$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $output = 'target/misa-netbsd'
    $kernel = "$output/netbsd-GENERIC64"
    New-Item -ItemType Directory -Path $output -Force | Out-Null
    $url = 'https://cdn.netbsd.org/pub/NetBSD/NetBSD-11.1/riscv-riscv64/binary/kernel/netbsd-GENERIC64.gz'
    $archiveHash = '6bdf1bd553071b26dd8dc6259e6b80c8e7c940d9d1ede69375a8a616df2c9b7ad14f72c906f13e40ee5f77e817611e81120f33ad8b337632d63079d283d227d5'
    $hash = '5eaf8e79972b830e740a4de1e22f09a3e8ccfa5d2a941edc5e9570dfe2319d9a'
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
    if (!(Test-Path -LiteralPath $kernel) -or (Get-FileHash -LiteralPath $kernel).Hash -ne $hash) {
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
    }

    if ($KernelOnly) { return }

    $cache = 'target/misa-sources'
    $source = "$cache/rescue.tgz"
    $rescue = '6c41c36bcdb70ef3bc9654e0bf4ba28164e1356bff07bcba945f246db13218e9e1177c3df449894e667bb07dead478cd1cf93db65a8038946963321bb81c13b3'
    New-Item -ItemType Directory -Path $cache -Force | Out-Null
    if (!(Test-Path -LiteralPath $source)) {
        curl.exe --fail --location --retry 4 --output "$source.part" 'https://cdn.netbsd.org/pub/NetBSD/NetBSD-11.1/riscv-riscv64/binary/sets/rescue.tgz'
        if ($LASTEXITCODE -or (Get-FileHash -Algorithm SHA512 -LiteralPath "$source.part").Hash -ne $rescue) {
            throw 'Rescue download or SHA-512 verification failed'
        }
        Move-Item -LiteralPath "$source.part" -Destination $source
    }
    if ((Get-FileHash -Algorithm SHA512 -LiteralPath $source).Hash -ne $rescue) {
        throw "Unexpected $source. Remove the invalid archive before retrying."
    }
    $build = @('buildx','build','--platform','linux/amd64','--build-context',"archives=$cache",
               '--build-context','workload=linux')
    if ($Rebuild) { $build += @('--no-cache-filter','disk') }
    $build += @('--output',"type=local,dest=$output",'netbsd')
    if (Get-Command docker -ErrorAction SilentlyContinue) { docker @build }
    else { wsl.exe --exec docker @build }
    if ($LASTEXITCODE -ne 0) { throw 'NetBSD disk build failed' }
    $digest = '76f723849e071f59ff84109ad1080e51088e337f181561aedff8cc83416fc802'
    if ((Get-FileHash -LiteralPath "$output/rootfs.img").Hash -ne $digest) {
        throw 'Unexpected NetBSD disk image'
    }
    Get-Content "$output/SHA256SUMS"
} finally {
    Pop-Location
}
