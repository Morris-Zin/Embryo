<#
.SYNOPSIS
    Create or remove a per-user Start Menu shortcut for the portable Khitmee Desktop build.

.DESCRIPTION
    The shortcut is written below the current user's Start Menu Programs folder. It does not use
    the all-users Start Menu, does not require administrator rights, and does not store or pass
    credentials. Setup runs a hidden one-time warm-up before creating the shortcut.
    Run from the extracted portable folder:

        powershell -NoProfile -ExecutionPolicy Bypass -File ".\Install Start Menu Shortcut.ps1"

    Use -Remove to delete the shortcut again.

.PARAMETER ProgramsDirectory
    Override the shortcut destination, for example to run setup in an isolated test directory.
#>
[CmdletBinding()]
param(
    [string]$ShortcutName = "Khitmee Desktop",
    [switch]$Remove,
    [string]$ProgramsDirectory
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

if ([string]::IsNullOrWhiteSpace($ShortcutName) -or $ShortcutName.IndexOfAny([System.IO.Path]::GetInvalidFileNameChars()) -ge 0) {
    throw "ShortcutName is empty or contains characters that are invalid in a file name."
}

$PortableRoot = $PSScriptRoot
$ExePath = Join-Path $PortableRoot "khitmee-desktop.exe"
$ProgramsDir = $ProgramsDirectory
if ([string]::IsNullOrWhiteSpace($ProgramsDir)) {
    $ProgramsDir = [Environment]::GetFolderPath([Environment+SpecialFolder]::Programs)
}
if ([string]::IsNullOrWhiteSpace($ProgramsDir)) {
    if ([string]::IsNullOrWhiteSpace($env:APPDATA)) {
        throw "Cannot locate the per-user Start Menu Programs folder."
    }
    $ProgramsDir = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
}
$ShortcutPath = Join-Path $ProgramsDir "$ShortcutName.lnk"

if ($Remove) {
    if (Test-Path -LiteralPath $ShortcutPath) {
        Remove-Item -LiteralPath $ShortcutPath -Force
        Write-Host "Removed per-user shortcut: $ShortcutPath"
    } else {
        Write-Host "Per-user shortcut does not exist: $ShortcutPath"
    }
    return
}

if (-not (Test-Path -LiteralPath $ExePath)) {
    throw "khitmee-desktop.exe was not found next to this script: $ExePath"
}

# Let Windows finish the first execution before making the shortcut available.
# Setup still creates the shortcut if the warm-up cannot run.
try {
    Start-Process -FilePath $ExePath -ArgumentList "--warmup" -WorkingDirectory $PortableRoot -WindowStyle Hidden -Wait
} catch {
    Write-Verbose "Desktop warm-up could not start: $($_.Exception.Message)"
}

New-Item -ItemType Directory -Path $ProgramsDir -Force | Out-Null
$shell = New-Object -ComObject WScript.Shell
try {
    $shortcut = $shell.CreateShortcut($ShortcutPath)
    try {
        $shortcut.TargetPath = $ExePath
        $shortcut.WorkingDirectory = $PortableRoot
        $shortcut.IconLocation = "$ExePath,0"
        $shortcut.Description = "Khitmee ERPNext native desktop"
        $shortcut.Save()
    } finally {
        [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($shortcut)
    }
} finally {
    [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($shell)
}

Write-Host "Installed per-user shortcut: $ShortcutPath"
Write-Host "No administrator rights or stored credentials are required."
