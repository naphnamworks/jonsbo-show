#Requires -RunAsAdministrator
$ErrorActionPreference = 'Stop'

$serviceName = 'NAPHAIOshow'
$installDir  = 'C:\Program Files\NAPH-AIOshow'

foreach ($name in @($serviceName, 'NAPHShow0c')) {
    $existing = Get-Service -Name $name -ErrorAction SilentlyContinue
    if ($existing) {
        Write-Host "Stopping $name..." -ForegroundColor Yellow
        Stop-Service -Name $name -Force -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 500
        sc.exe delete $name | Out-Null
        Write-Host "Deleted Windows Service '$name'." -ForegroundColor Green
    }
}

foreach ($dir in @($installDir, 'C:\Program Files\NAPH-Show0c')) {
    if (Test-Path $dir) {
        Remove-Item -Path $dir -Recurse -Force
        Write-Host "Removed $dir" -ForegroundColor Green
    }
}

$lnkPath = Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs\NAPH-AIOshow.lnk'
if (Test-Path $lnkPath) {
    Remove-Item -Path $lnkPath -Force
    Write-Host "Removed Start Menu shortcut." -ForegroundColor Green
}

Write-Host "Uninstalled NAPH-AIOshow cleanly." -ForegroundColor Green
