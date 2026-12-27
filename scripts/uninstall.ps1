<#
.SYNOPSIS
    Uninstalls glassalt cleanly (stops process, removes shortcut, startup entry, and files).
#>
param(
    [switch]$KeepSettings
)

$ErrorActionPreference = "Stop"

Get-Process -Name "glassalt" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 250

$RunKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
Remove-ItemProperty -Path $RunKey -Name "glassalt" -ErrorAction SilentlyContinue

$ShortcutPath = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\glassalt.lnk"
if (Test-Path $ShortcutPath) { Remove-Item $ShortcutPath -Force }

$InstallDir = Join-Path $env:LOCALAPPDATA "glassalt"
if (Test-Path $InstallDir) { Remove-Item $InstallDir -Recurse -Force }

if (-not $KeepSettings) {
    $ConfigDir = Join-Path $env:APPDATA "glassalt"
    if (Test-Path $ConfigDir) { Remove-Item $ConfigDir -Recurse -Force }
}

Write-Host "glassalt uninstalled cleanly." -ForegroundColor Green
