@echo off
if exist "C:\Program Files\NAPH-AIOshow\naph-aioshow.exe" (
    "C:\Program Files\NAPH-AIOshow\naph-aioshow.exe" --ui
) else if exist "%~dp0naph-aioshow.exe" (
    "%~dp0naph-aioshow.exe" --ui
) else if exist "%~dp0dist\naph-aioshow.exe" (
    "%~dp0dist\naph-aioshow.exe" --ui
) else (
    echo Khong tim thay naph-aioshow.exe! Hay chay CAI-DAT.bat truoc.
    pause
)
