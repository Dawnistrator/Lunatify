param(
    [switch]$Rebuild
)

$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
Push-Location $RepoRoot

try {
    # Read crate version from Cargo.toml
    $cargoToml = Get-Content -Raw (Join-Path $RepoRoot "Cargo.toml")
    if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        throw "Could not determine version from Cargo.toml"
    }

    $ReleaseExe = Join-Path $RepoRoot "target\release\lunatify.exe"
    if ($Rebuild -or -not (Test-Path $ReleaseExe)) {
        Write-Host "Building release binary (cargo build --release)..."
        & cargo build --release
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build --release failed with exit code $LASTEXITCODE"
        }
    }

    $DistDir = Join-Path $RepoRoot "dist"
    if (Test-Path $DistDir) {
        Remove-Item -Recurse -Force $DistDir
    }
    New-Item -ItemType Directory -Path $DistDir | Out-Null

    # 1. Build Portable ZIP
    $PortableFolderName = "Lunatify-$Version-portable"
    $StagingDir = Join-Path $DistDir $PortableFolderName
    $StagingCovers = Join-Path $StagingDir "assets\covers"
    New-Item -ItemType Directory -Path $StagingCovers -Force | Out-Null

    Copy-Item $ReleaseExe (Join-Path $StagingDir "lunatify.exe")
    Copy-Item (Join-Path $RepoRoot "assets\covers\*.png") $StagingCovers
    Copy-Item (Join-Path $RepoRoot "LICENSE") (Join-Path $StagingDir "LICENSE")
    Copy-Item (Join-Path $RepoRoot "THIRD_PARTY_LICENSES.md") (Join-Path $StagingDir "THIRD_PARTY_LICENSES.md")

    $PortableReadme = @"
Lunatify $Version (Windows x86_64 Portable)
===========================================

How to Run
----------
1. Extract this folder anywhere on your PC.
2. Double-click lunatify.exe (keep the assets\covers folder alongside it).
3. Open Settings (comma key or gear icon), enter your Spotify Client ID,
   and sign in with an active Spotify Premium account.

Requirements
------------
- Windows 11 (x86_64)
- Active Spotify Premium account
- Personal Spotify Client ID with Redirect URI:
  http://127.0.0.1:8888/callback

Local Data Paths
----------------
- Preferences (non-secret): %APPDATA%\Lunatify\config.toml
- Bounded disk cache:       %LOCALAPPDATA%\Lunatify\cache
- OAuth credentials:        Windows Credential Manager

License: GPL-3.0-only (see LICENSE and THIRD_PARTY_LICENSES.md).
"@
    Set-Content -Path (Join-Path $StagingDir "README.txt") -Value $PortableReadme -Encoding UTF8

    $PortableZip = Join-Path $DistDir "Lunatify-$Version-windows-x86_64-portable.zip"
    Compress-Archive -Path $StagingDir -DestinationPath $PortableZip -CompressionLevel Optimal
    Remove-Item -Recurse -Force $StagingDir

    # 2. Build Windows Installer via Inno Setup 6
    $IsccCandidates = @(
        (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe"),
        (Join-Path ${env:ProgramFiles(x86)} "Inno Setup 6\ISCC.exe"),
        (Join-Path $env:ProgramFiles "Inno Setup 6\ISCC.exe")
    )
    $Iscc = $IsccCandidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
    if (-not $Iscc) {
        $cmd = Get-Command iscc -ErrorAction SilentlyContinue
        if ($cmd) { $Iscc = $cmd.Source }
    }
    if (-not $Iscc) {
        throw "Inno Setup 6 (ISCC.exe) not found. Install via: winget install JRSoftware.InnoSetup"
    }

    $IssPath = Join-Path $RepoRoot "packaging\lunatify.iss"
    & $Iscc "/DMyAppVersion=$Version" $IssPath
    if ($LASTEXITCODE -ne 0) {
        throw "ISCC.exe failed with exit code $LASTEXITCODE"
    }

    $InstallerExe = Join-Path $DistDir "Lunatify-$Version-windows-x86_64-setup.exe"
    if (-not (Test-Path $InstallerExe)) {
        throw "Expected installer output not found at $InstallerExe"
    }

    # 3. Generate SHA-256 Checksums
    $Artifacts = @($InstallerExe, $PortableZip)
    $ChecksumLines = foreach ($file in $Artifacts) {
        $hash = (Get-FileHash -Path $file -Algorithm SHA256).Hash.ToLowerInvariant()
        "$hash  $(Split-Path -Leaf $file)"
    }
    $ChecksumFile = Join-Path $DistDir "SHA256SUMS.txt"
    Set-Content -Path $ChecksumFile -Value $ChecksumLines -Encoding Ascii

    Write-Host ""
    Write-Host "Release packages built successfully in ${DistDir}:"
    Get-ChildItem $DistDir | Select-Object Name, Length | Format-Table -AutoSize
    Get-Content $ChecksumFile
}
finally {
    Pop-Location
}
