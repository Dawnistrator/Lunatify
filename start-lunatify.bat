@echo off
setlocal
cd /d "%~dp0"

if /i "%~1"=="--debug" (
    echo Building Lunatify (debug)...
    cargo build
    if errorlevel 1 (
        echo Build failed.
        pause
        exit /b 1
    )
    start "" "target\debug\lunatify.exe"
    exit /b 0
)

if /i "%~1"=="--rebuild" goto build_release
if exist "target\release\lunatify.exe" goto launch_release

:build_release
echo Building Lunatify (release LTO)...
cargo build --release
if errorlevel 1 (
    echo Release build failed.
    pause
    exit /b 1
)

:launch_release
start "" "target\release\lunatify.exe"
