@echo off
setlocal
cd /d "%~dp0"

if /i "%~1"=="--debug" goto build_debug
if /i "%~1"=="--rebuild" goto build_release
if exist "target\release\lunatify.exe" goto launch_release

:build_release
echo Building Lunatify release binary...
cargo build --release
if errorlevel 1 goto build_failed

:launch_release
start "" "%~dp0target\release\lunatify.exe"
exit /b 0

:build_debug
echo Building Lunatify debug binary...
cargo build
if errorlevel 1 goto build_failed
start "" "%~dp0target\debug\lunatify.exe"
exit /b 0

:build_failed
echo Build failed.
pause
exit /b 1
