#Requires -RunAsAdministrator
$ErrorActionPreference = 'Stop'

$serviceName = 'NAPHAIOshow'
$displayName = 'NAPH-AIOshow (Jonsbo Digital Display Service)'
$installDir  = 'C:\Program Files\NAPH-AIOshow'
$installExe  = Join-Path $installDir 'naph-aioshow.exe'
$dataDir     = 'C:\ProgramData\NAPH-AIOshow'

$projectRoot = Split-Path -Parent $PSScriptRoot
$candidateExes = @(
    (Join-Path $projectRoot 'naph-aioshow.exe'),
    (Join-Path $projectRoot 'dist\naph-aioshow.exe')
)
$distExe = $candidateExes | Where-Object { Test-Path $_ } | Select-Object -First 1

if (-not $distExe) {
    throw "Binary 'naph-aioshow.exe' not found. Run scripts\build.ps1 first or extract the full release zip."
}

# 1. Clean up legacy prototype service (NAPHShow0c) if installed
$legacySvc = Get-Service -Name 'NAPHShow0c' -ErrorAction SilentlyContinue
if ($legacySvc) {
    Write-Host "Removing legacy service NAPHShow0c..." -ForegroundColor Yellow
    Stop-Service -Name 'NAPHShow0c' -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 400
    sc.exe delete 'NAPHShow0c' | Out-Null
    if (Test-Path 'C:\Program Files\NAPH-Show0c') {
        Remove-Item 'C:\Program Files\NAPH-Show0c' -Recurse -Force -ErrorAction SilentlyContinue
    }
}

# 2. Ensure PawnIO driver is installed
$pawnSvc = Get-Service -Name 'PawnIO' -ErrorAction SilentlyContinue
if (-not $pawnSvc) {
    Write-Host "PawnIO driver not found. Installing namazso.PawnIO via winget..." -ForegroundColor Yellow
    winget install --id namazso.PawnIO --exact --accept-package-agreements --accept-source-agreements
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to install PawnIO via winget. Please install manually from https://pawnio.eu/"
    }
} else {
    Write-Host "PawnIO driver already installed (Status: $($pawnSvc.Status))." -ForegroundColor Green
    if ($pawnSvc.Status -ne 'Running') {
        Start-Service -Name 'PawnIO' -ErrorAction SilentlyContinue
    }
}

# 3. Stop existing NAPHAIOshow service if present
$existing = Get-Service -Name $serviceName -ErrorAction SilentlyContinue
if ($existing) {
    Write-Host "Stopping existing $serviceName service..." -ForegroundColor Yellow
    Stop-Service -Name $serviceName -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 500
    sc.exe delete $serviceName | Out-Null
    Start-Sleep -Milliseconds 500
}

# 4. Copy executable to local NTFS path (available at boot before user/cloud drives mount)
New-Item -ItemType Directory -Path $installDir -Force | Out-Null
Copy-Item -Path $distExe -Destination $installExe -Force
Write-Host "Installed binary to $installExe" -ForegroundColor Cyan

# 5. Prepare shared config/status folder writable by standard Users (so --ui needs zero UAC)
New-Item -ItemType Directory -Path $dataDir -Force | Out-Null
icacls $dataDir /grant '*S-1-5-32-545:(OI)(CI)M' /Q | Out-Null

# 6. Register and start Windows Service (auto-start at boot, zero UAC popups)
sc.exe create $serviceName binPath= "`"$installExe`"" start= auto DisplayName= "`"$displayName`"" depend= PawnIO | Out-Null
if ($LASTEXITCODE -ne 0) {
    throw "sc.exe create failed with exit code $LASTEXITCODE"
}
sc.exe description $serviceName "Ultra-lightweight Rust service displaying AMD/Intel CPU & NVIDIA GPU telemetry on Jonsbo/Ocypus/Ruituo USB HID digital displays." | Out-Null
sc.exe failure $serviceName reset= 86400 actions= restart/5000/restart/5000/restart/10000 | Out-Null

Start-Service -Name $serviceName
Start-Sleep -Milliseconds 800
$svc = Get-Service -Name $serviceName

# 7. Create Start Menu shortcut for NAPH-AIOshow Control Panel UI
try {
    $startMenu = Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs'
    $lnkPath = Join-Path $startMenu 'NAPH-AIOshow.lnk'
    $ws = New-Object -ComObject WScript.Shell
    $sc = $ws.CreateShortcut($lnkPath)
    $sc.TargetPath = $installExe
    $sc.Arguments = '--ui'
    $sc.WorkingDirectory = $installDir
    $sc.Description = 'Open NAPH-AIOshow Live Control Panel'
    $sc.Save()
    Write-Host "Created Start Menu shortcut: NAPH-AIOshow" -ForegroundColor Cyan
} catch {
    Write-Host "Note: Could not create Start Menu shortcut ($($_.Exception.Message))" -ForegroundColor DarkYellow
}

Write-Host ""
Write-Host "========================================" -ForegroundColor Green
Write-Host " NAPH-AIOshow installed successfully!" -ForegroundColor Green
Write-Host " Service status : $($svc.Status)" -ForegroundColor Green
Write-Host " Config folder  : $dataDir" -ForegroundColor DarkGray
Write-Host "========================================" -ForegroundColor Green
