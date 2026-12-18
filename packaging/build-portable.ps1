#Requires -Version 5.1
<#
.SYNOPSIS
    Builds release portable Windows executables (`dmap-gui.exe` and `dmap-cli.exe`)
    and packages them into a versioned ZIP archive with SHA-256 checksums.
#>
param(
    # Defaults to the [workspace.package] version in Cargo.toml.
    [string]$Version = "",
    [string]$OutDir = "dist"
)

$ErrorActionPreference = "Stop"
$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
Push-Location $RepoRoot

try {
    if (-not $Version) {
        $manifest = Get-Content (Join-Path $RepoRoot "Cargo.toml") -Raw
        if ($manifest -match '(?m)^\[workspace\.package\][\s\S]*?^version\s*=\s*"([^"]+)"') {
            $Version = $Matches[1]
        } else {
            throw "Could not read the workspace version from Cargo.toml; pass -Version explicitly."
        }
    }

    Write-Host "==> Building release binaries (LTO fat, stripped symbols)..." -ForegroundColor Cyan
    cargo build --release --workspace
    if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed" }

    $StageName = "dmap-$Version-x86_64-pc-windows-msvc-portable"
    $DistPath = Join-Path $RepoRoot $OutDir
    $StageDir = Join-Path $DistPath $StageName
    $ZipPath = Join-Path $DistPath "$StageName.zip"

    if (Test-Path $StageDir) { Remove-Item -Recurse -Force $StageDir }
    New-Item -ItemType Directory -Force -Path $StageDir | Out-Null

    Copy-Item "target\release\dmap-gui.exe" (Join-Path $StageDir "dmap-gui.exe")
    Copy-Item "target\release\dmap-cli.exe" (Join-Path $StageDir "dmap-cli.exe")
    if (Test-Path "README.md") { Copy-Item "README.md" (Join-Path $StageDir "README.md") }
    foreach ($lic in @("LICENSE-MIT", "LICENSE-APACHE")) { if (Test-Path $lic) { Copy-Item $lic (Join-Path $StageDir $lic) } }

    if (Test-Path $ZipPath) { Remove-Item -Force $ZipPath }
    Compress-Archive -Path (Join-Path $StageDir "*") -DestinationPath $ZipPath -CompressionLevel Optimal

    $GuiHash = (Get-FileHash (Join-Path $StageDir "dmap-gui.exe") -Algorithm SHA256).Hash
    $CliHash = (Get-FileHash (Join-Path $StageDir "dmap-cli.exe") -Algorithm SHA256).Hash
    $ZipHash = (Get-FileHash $ZipPath -Algorithm SHA256).Hash

    $ChecksumsPath = Join-Path $DistPath "SHA256SUMS.txt"
    @(
        "$ZipHash  $StageName.zip"
        "$GuiHash  dmap-gui.exe"
        "$CliHash  dmap-cli.exe"
    ) | Set-Content -Encoding UTF8 $ChecksumsPath

    Write-Host "==> Portable bundle ready: $ZipPath" -ForegroundColor Green
    Write-Host "    dmap-gui.exe SHA256: $GuiHash"
    Write-Host "    dmap-cli.exe SHA256: $CliHash"
    Write-Host "    ZIP          SHA256: $ZipHash"
}
finally {
    Pop-Location
}
