<#
.SYNOPSIS
    Installs glassalt cleanly into %LOCALAPPDATA%\glassalt with a Start Menu shortcut.
.DESCRIPTION
    Builds from local source (default when Cargo is available) or copies an existing
    release binary. Local builds avoid unsigned-binary SmartScreen / Smart App Control
    warnings completely. No elevation required.
.PARAMETER Startup
    Also register glassalt to launch at sign-in via HKCU\...\Run.
.PARAMETER Launch
    Start glassalt immediately after installation.
#>
param(
    [switch]$Startup,
    [switch]$Launch
)

$ErrorActionPreference = "Stop"

$InstallDir = Join-Path $env:LOCALAPPDATA "glassalt"
$DestExe = Join-Path $InstallDir "glassalt.exe"
$StartMenuDir = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
$ShortcutPath = Join-Path $StartMenuDir "glassalt.lnk"

$RepoRoot = Split-Path -Parent $PSScriptRoot
$LocalRelease = Join-Path $RepoRoot "target\release\glassalt.exe"

if (-not (Test-Path $LocalRelease)) {
    if (Get-Command cargo -ErrorAction SilentlyContinue) {
        Write-Host "Building glassalt (release)..." -ForegroundColor Cyan
        Push-Location $RepoRoot
        try {
            cargo build --release
            if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed" }
        } finally {
            Pop-Location
        }
    } else {
        throw "No release binary found at $LocalRelease and 'cargo' is not installed."
    }
}

Get-Process -Name "glassalt" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 250

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
Copy-Item $LocalRelease $DestExe -Force

$WshShell = New-Object -ComObject WScript.Shell
$Shortcut = $WshShell.CreateShortcut($ShortcutPath)
$Shortcut.TargetPath = $DestExe
$Shortcut.WorkingDirectory = $InstallDir
$Shortcut.Description = "glassalt — Liquid Glass Alt+Tab switcher for Windows 11"
$Shortcut.Save()

if ($Startup) {
    $RunKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
    Set-ItemProperty -Path $RunKey -Name "glassalt" -Value "`"$DestExe`""
    Write-Host "Registered launch at startup." -ForegroundColor Green
}

Write-Host "Installed: $DestExe" -ForegroundColor Green
Write-Host "Shortcut:  $ShortcutPath" -ForegroundColor Green
Write-Host "Uninstall: powershell -ExecutionPolicy Bypass -File scripts\uninstall.ps1" -ForegroundColor DarkGray

if ($Launch) {
    Start-Process $DestExe
    Write-Host "glassalt launched (look in your system tray)." -ForegroundColor Cyan
}
