@echo off
title NAPH-AIOshow - Cai dat tu dong
net session >nul 2>&1
if %errorLevel% neq 0 (
    echo Dang yeu cau quyen Administrator de cai dat NAPH-AIOshow...
    powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -Verb RunAs"
    exit /b
)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\install-service.ps1"
echo.
pause
