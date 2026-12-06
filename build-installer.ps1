#Requires -Version 5.1
<#
.SYNOPSIS
    Builds WWM MIDI Player (Rust/Tauri) and packages it into a Windows setup executable.

.DESCRIPTION
    Compiles the release app in src-tauri (cargo build --release), then compiles
    installer.iss with the Inno Setup Compiler (ISCC.exe), passing the version from
    src-tauri/Cargo.toml - the single place the version is written. The setup lands
    at Output\wwm-player-setup.exe, the asset name the in-app updater downloads.

    Requires:
      - Rust (https://rustup.rs) with the MSVC toolchain.
      - Inno Setup 6 or 7 (https://jrsoftware.org/isdl.php), for ISCC.exe.
      - TOH.sf2 in the repository root (Git LFS: git lfs pull).
#>

[CmdletBinding()]
param(
    # Path to ISCC.exe. Defaults to PATH, then the registry, then Program Files.
    [string]$Iscc
)

$ErrorActionPreference = "Stop"
Set-Location -Path $PSScriptRoot

function Get-AppVersion {
    $manifest = Get-Content -Path (Join-Path $PSScriptRoot "src-tauri\Cargo.toml") -Raw
    $match = [regex]::Match($manifest, '(?m)^version\s*=\s*"([^"]+)"')
    if (-not $match.Success) { throw "No version found in src-tauri/Cargo.toml." }
    return $match.Groups[1].Value
}

function Find-IsccViaRegistry {
    # Inno Setup registers an uninstall entry with its InstallLocation, wherever it was installed.
    $roots = @(
        "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        "HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
        "HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"
    )
    foreach ($root in $roots) {
        if (-not (Test-Path $root)) { continue }
        $entries = Get-ChildItem $root -ErrorAction SilentlyContinue | Get-ItemProperty -ErrorAction SilentlyContinue |
            Where-Object { $_.DisplayName -like "Inno Setup*" -and $_.InstallLocation }
        foreach ($entry in $entries) {
            $candidate = Join-Path $entry.InstallLocation "ISCC.exe"
            if (Test-Path $candidate) { return $candidate }
        }
    }
    return $null
}

function Find-Iscc {
    if ($Iscc) { return $Iscc }
    $onPath = Get-Command "ISCC.exe" -ErrorAction SilentlyContinue
    if ($onPath) { return $onPath.Source }
    $viaRegistry = Find-IsccViaRegistry
    if ($viaRegistry) { return $viaRegistry }
    foreach ($base in @($Env:ProgramFiles, ${Env:ProgramFiles(x86)})) {
        foreach ($version in 7, 6) {
            $candidate = Join-Path $base "Inno Setup $version\ISCC.exe"
            if (Test-Path $candidate) { return $candidate }
        }
    }
    return $null
}

if (-not (Test-Path "TOH.sf2") -or (Get-Item "TOH.sf2").Length -lt 1MB) {
    throw "TOH.sf2 is missing or only a Git LFS pointer - run 'git lfs pull'."
}

$version = Get-AppVersion
Write-Host "==> Building WWM MIDI Player $version (cargo build --release)..." -ForegroundColor Cyan
Push-Location src-tauri
try {
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE." }
} finally {
    Pop-Location
}
$exe = Join-Path $PSScriptRoot "src-tauri\target\release\wwm-player.exe"
if (-not (Test-Path $exe)) { throw "Expected build output not found: $exe" }

$isccExe = Find-Iscc
if (-not $isccExe) {
    throw "ISCC.exe (Inno Setup Compiler) not found. Install Inno Setup from " + `
          "https://jrsoftware.org/isdl.php, or pass its path with -Iscc."
}
Write-Host "==> Compiling installer with Inno Setup ($isccExe)..." -ForegroundColor Cyan
& $isccExe "/DMyAppVersion=$version" "installer.iss"
if ($LASTEXITCODE -ne 0) { throw "Inno Setup compilation failed with exit code $LASTEXITCODE." }

Write-Host "==> Setup created: $(Join-Path $PSScriptRoot 'Output\wwm-player-setup.exe') ($version)" -ForegroundColor Green
