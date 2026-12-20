$ErrorActionPreference = 'Stop'

$projectRoot = Split-Path -Parent $PSScriptRoot
$targetDir = Join-Path $env:LOCALAPPDATA 'naph-aioshow-target'
$distDir = Join-Path $projectRoot 'dist'

Write-Host "Building NAPH-AIOshow (release) using local target dir: $targetDir" -ForegroundColor Cyan
$env:CARGO_TARGET_DIR = $targetDir

Push-Location $projectRoot
try {
    cargo build --release
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed with exit code $LASTEXITCODE"
    }
} finally {
    Pop-Location
}

New-Item -ItemType Directory -Path $distDir -Force | Out-Null
$srcExe = Join-Path $targetDir 'release\naph-aioshow.exe'
$dstExe = Join-Path $distDir 'naph-aioshow.exe'
Copy-Item -Path $srcExe -Destination $dstExe -Force

# Remove old binary name if present
$oldExe = Join-Path $distDir 'naph-show0c.exe'
if (Test-Path $oldExe) { Remove-Item $oldExe -Force }

$sizeKB = [Math]::Round((Get-Item $dstExe).Length / 1KB, 1)
Write-Host "Build succeeded: $dstExe ($sizeKB KB)" -ForegroundColor Green
