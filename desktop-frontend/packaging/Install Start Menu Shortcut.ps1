<#
.SYNOPSIS
    Create or remove a per-user Start Menu shortcut for the portable Khitmee Desktop build.

.DESCRIPTION
    The shortcut is written below the current user's Start Menu Programs folder. It does not use
    the all-users Start Menu, does not require administrator rights, and does not store or pass
    credentials. Run from the extracted portable folder:

        powershell -NoProfile -ExecutionPolicy Bypass -File ".\Install Start Menu Shortcut.ps1"

    Use -Remove to delete the shortcut again.
#>
[CmdletBinding()]
param(
    [string]$ShortcutName = "Khitmee Desktop",
    [switch]$Remove
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

if ([string]::IsNullOrWhiteSpace($ShortcutName) -or $ShortcutName.IndexOfAny([System.IO.Path]::GetInvalidFileNameChars()) -ge 0) {
    throw "ShortcutName is empty or contains characters that are invalid in a file name."
}

$PortableRoot = $PSScriptRoot
$ExePath = Join-Path $PortableRoot "khitmee-desktop.exe"
$ProgramsDir = [Environment]::GetFolderPath([Environment+SpecialFolder]::Programs)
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
