# One-time setup on a new machine: installs what is missing (CUETools, Rust, the
# MinGW linker tools) with winget and builds jewelcase.exe. Safe to run again to rebuild.
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

function Install-WithWinget($id) {
    if (-not (Get-Command winget -ErrorAction SilentlyContinue)) {
        throw "winget is needed to install $id (get 'App Installer' from the Microsoft Store)."
    }
    Write-Host "Installing $id ..."
    winget install --id $id -e --accept-source-agreements --accept-package-agreements --disable-interactivity
    if ($LASTEXITCODE -ne 0) { throw "Installing $id failed." }
}

$packages = "$env:LOCALAPPDATA\Microsoft\WinGet\Packages"

# CUETools: the ripper and the FLAC encoder that jewelcase drives.
if (-not (Get-ChildItem $packages -Directory -Filter 'gchudov.CUETools*' -ErrorAction SilentlyContinue)) {
    Install-WithWinget 'gchudov.CUETools'
}

# Rust.
$cargoBin = "$env:USERPROFILE\.cargo\bin"
if (-not (Test-Path "$cargoBin\rustup.exe")) {
    Install-WithWinget 'Rustlang.Rustup'
    # Build with the GNU host, which does not need Visual Studio.
    & "$cargoBin\rustup.exe" set default-host x86_64-pc-windows-gnu
}

# MinGW-w64: provides dlltool, which the GNU Rust toolchain needs for linking.
$mingw = Get-ChildItem $packages -Directory -Filter 'BrechtSanders.WinLibs*' -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $mingw) {
    Install-WithWinget 'BrechtSanders.WinLibs.POSIX.UCRT'
    $mingw = Get-ChildItem $packages -Directory -Filter 'BrechtSanders.WinLibs*' | Select-Object -First 1
}
$env:PATH = "$cargoBin;$($mingw.FullName)\mingw64\bin;$env:PATH"

# Build. rustup downloads the toolchain named in rust-toolchain.toml if it is missing.
Write-Host 'Building jewelcase (the first build takes a few minutes) ...'
cargo build --release
if ($LASTEXITCODE -ne 0) { throw 'Build failed.' }

$exe = Join-Path $PSScriptRoot 'target\release\jewelcase.exe'
Write-Host ''
Write-Host "Done: $exe"
Write-Host 'Start it, open Settings and set the CD drive and the music library folder.'
