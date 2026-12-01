<#
.SYNOPSIS
    Build and package the portable Windows x64 zip distribution for Khitmee Desktop.

.DESCRIPTION
    1. Configures OpenSSL environment variables (OPENSSL_DIR, OPENSSL_LIB_DIR, OPENSSL_INCLUDE_DIR).
    2. Runs `cargo build --release --locked -p khitmee-desktop` using `cargo-msvc.cmd`
       (or `vcvars64.bat` fallback) unless `-SkipBuild` is specified.
    3. Stages `khitmee-desktop.exe`, required OpenSSL runtime DLLs (`libcrypto*.dll`, `libssl*.dll`),
       `Launch Khitmee Desktop.cmd`, `README.txt`, and `khitmee.ico` into
       `desktop-frontend/dist/<OutputName>/`.
    4. Creates `desktop-frontend/dist/<OutputName>.zip` and verifies its contents.
#>
[CmdletBinding()]
param(
    [switch]$SkipBuild,
    [string]$OpenSslDir = $(if ($env:OPENSSL_DIR) { $env:OPENSSL_DIR } else { "C:\Program Files\OpenSSL-Win64" }),
    [string]$Profile = "release",
    [string]$OutputName = "Khitmee-Desktop-win64"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$DesktopRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$DistRoot = Join-Path $DesktopRoot "dist"
$StageDir = Join-Path $DistRoot $OutputName
$ZipPath = Join-Path $DistRoot "$OutputName.zip"
$CargoMsvc = Join-Path $DesktopRoot "cargo-msvc.cmd"
$AssetsDir = Join-Path $DesktopRoot "crates\khitmee-desktop\assets"

function Find-VcVars64 {
    $candidates = @(
        "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat",
        "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat",
        "C:\Program Files\Microsoft Visual Studio\2022\Professional\VC\Auxiliary\Build\vcvars64.bat",
        "C:\Program Files\Microsoft Visual Studio\2022\Enterprise\VC\Auxiliary\Build\vcvars64.bat"
    )
    foreach ($candidate in $candidates) {
        if (Test-Path -LiteralPath $candidate) {
            return $candidate
        }
    }
    return $null
}

# 1. Configure OpenSSL environment
if (-not (Test-Path -LiteralPath $OpenSslDir)) {
    throw "OpenSSL directory not found: $OpenSslDir. Set -OpenSslDir or OPENSSL_DIR."
}

$OpenSslBinDir = Join-Path $OpenSslDir "bin"
$OpenSslIncludeDir = Join-Path $OpenSslDir "include"
$OpenSslLibDir = Join-Path $OpenSslDir "lib\VC\x64\MD"
if (-not (Test-Path -LiteralPath $OpenSslLibDir)) {
    $OpenSslLibDir = Join-Path $OpenSslDir "lib"
}

$env:OPENSSL_DIR = $OpenSslDir
$env:OPENSSL_LIB_DIR = $OpenSslLibDir
$env:OPENSSL_INCLUDE_DIR = $OpenSslIncludeDir

Write-Host "[pack] Desktop root   : $DesktopRoot"
Write-Host "[pack] OPENSSL_DIR    : $env:OPENSSL_DIR"
Write-Host "[pack] OPENSSL_LIB_DIR: $env:OPENSSL_LIB_DIR"

# 2. Build khitmee-desktop
if (-not $SkipBuild) {
    $cargoArgs = @("build", "--locked", "-p", "khitmee-desktop")
    if ($Profile -eq "release") {
        $cargoArgs += "--release"
    } elseif ($Profile -ne "debug") {
        $cargoArgs += @("--profile", $Profile)
    }

    Write-Host "[pack] Running: cargo $($cargoArgs -join ' ')"
    Push-Location $DesktopRoot
    try {
        if (Test-Path -LiteralPath $CargoMsvc) {
            & cmd.exe /c "`"$CargoMsvc`" cargo $($cargoArgs -join ' ')"
        } else {
            $vcvars = Find-VcVars64
            if (-not $vcvars) {
                throw "Neither cargo-msvc.cmd nor vcvars64.bat was found."
            }
            & cmd.exe /c "call `"$vcvars`" >nul && cargo $($cargoArgs -join ' ')"
        }
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build failed with exit code $LASTEXITCODE."
        }
    } finally {
        Pop-Location
    }
} else {
    Write-Host "[pack] -SkipBuild specified; using existing compiled binary."
}

# 3. Validate compiled executable and OpenSSL runtime DLLs
$ExePath = Join-Path $DesktopRoot "target\$Profile\khitmee-desktop.exe"
if (-not (Test-Path -LiteralPath $ExePath)) {
    throw "Expected executable not found: $ExePath"
}

if (-not (Test-Path -LiteralPath $OpenSslBinDir)) {
    throw "OpenSSL bin directory not found: $OpenSslBinDir"
}

$CryptoDlls = @(Get-ChildItem -LiteralPath $OpenSslBinDir -Filter "libcrypto*.dll" -File)
$SslDlls = @(Get-ChildItem -LiteralPath $OpenSslBinDir -Filter "libssl*.dll" -File)

if ($CryptoDlls.Count -eq 0) {
    throw "No libcrypto*.dll found in $OpenSslBinDir"
}
if ($SslDlls.Count -eq 0) {
    throw "No libssl*.dll found in $OpenSslBinDir"
}

# 4. Stage portable directory
New-Item -ItemType Directory -Path $DistRoot -Force | Out-Null
if (Test-Path -LiteralPath $StageDir) {
    Remove-Item -LiteralPath $StageDir -Recurse -Force
}
New-Item -ItemType Directory -Path $StageDir -Force | Out-Null

Copy-Item -LiteralPath $ExePath -Destination (Join-Path $StageDir "khitmee-desktop.exe") -Force

foreach ($dll in ($CryptoDlls + $SslDlls)) {
    Copy-Item -LiteralPath $dll.FullName -Destination (Join-Path $StageDir $dll.Name) -Force
}

$IcoPath = Join-Path $AssetsDir "khitmee.ico"
if (Test-Path -LiteralPath $IcoPath) {
    Copy-Item -LiteralPath $IcoPath -Destination (Join-Path $StageDir "khitmee.ico") -Force
}

$LauncherContent = @"
@echo off
setlocal
cd /d "%~dp0"
set "PATH=%~dp0;%PATH%"

if exist "%~dp0khitmee.env" (
    for /f "usebackq eol=# tokens=1,* delims==" %%A in ("%~dp0khitmee.env") do (
        if not "%%~A"=="" set "%%~A=%%~B"
    )
)

start "" "%~dp0khitmee-desktop.exe" %*
endlocal
"@
$LauncherPath = Join-Path $StageDir "Launch Khitmee Desktop.cmd"
[System.IO.File]::WriteAllText($LauncherPath, $LauncherContent, [System.Text.UTF8Encoding]::new($false))

$BuildTimestamp = (Get-Date).ToUniversalTime().ToString("yyyy-MM-dd HH:mm:ss 'UTC'")
$DllNames = (($CryptoDlls + $SslDlls) | ForEach-Object { "  - $($_.Name)" }) -join "`r`n"
$ReadmeContent = @"
Khitmee Desktop (Portable Windows x64)
======================================
Built: $BuildTimestamp

Contents
--------
  - khitmee-desktop.exe          Native Slint desktop application
  - Launch Khitmee Desktop.cmd   Portable launcher (configures local DLL path)
$DllNames
  - khitmee.ico                  Application icon

Quick Start
-----------
1. Extract this entire folder to any writable location (for example, C:\Khitmee-Desktop\).
2. Double-click "Launch Khitmee Desktop.cmd" (or run khitmee-desktop.exe directly).

Optional Configuration
----------------------
To pre-configure ERPNext connection settings, create a file named "khitmee.env"
next to "Launch Khitmee Desktop.cmd" with KEY=VALUE lines (comments start with #):

  KHITMEE_ERP_URL=https://erp.example.com
  KHITMEE_WAREHOUSE=Stores - K

Troubleshooting
---------------
- Keep all libcrypto*.dll and libssl*.dll files in the same folder as khitmee-desktop.exe.
- If Windows SmartScreen prompts on first run, click "More info" -> "Run anyway".
"@
$ReadmePath = Join-Path $StageDir "README.txt"
[System.IO.File]::WriteAllText($ReadmePath, $ReadmeContent, [System.Text.UTF8Encoding]::new($false))

# 5. Create portable ZIP archive
if (Test-Path -LiteralPath $ZipPath) {
    Remove-Item -LiteralPath $ZipPath -Force
}

Add-Type -AssemblyName System.IO.Compression.FileSystem
[System.IO.Compression.ZipFile]::CreateFromDirectory(
    $StageDir,
    $ZipPath,
    [System.IO.Compression.CompressionLevel]::Optimal,
    $true
)

# 6. Verify archive contents
$zip = [System.IO.Compression.ZipFile]::OpenRead($ZipPath)
try {
    $entries = @($zip.Entries)
    $names = @($entries | ForEach-Object { $_.FullName -replace '\\', '/' })

    $requiredExact = @(
        "$OutputName/khitmee-desktop.exe",
        "$OutputName/Launch Khitmee Desktop.cmd",
        "$OutputName/README.txt"
    )
    foreach ($req in $requiredExact) {
        if ($names -notcontains $req) {
            throw "Archive verification failed: missing required entry '$req'."
        }
    }

    $exeEntry = $entries | Where-Object { ($_.FullName -replace '\\', '/') -eq "$OutputName/khitmee-desktop.exe" } | Select-Object -First 1
    if ($exeEntry.Length -le 0) {
        throw "Archive verification failed: khitmee-desktop.exe is empty."
    }

    $hasCrypto = @($names | Where-Object { $_ -like "$OutputName/libcrypto*.dll" }).Count -gt 0
    $hasSsl = @($names | Where-Object { $_ -like "$OutputName/libssl*.dll" }).Count -gt 0
    if (-not $hasCrypto) {
        throw "Archive verification failed: missing libcrypto*.dll."
    }
    if (-not $hasSsl) {
        throw "Archive verification failed: missing libssl*.dll."
    }

    Write-Host ""
    Write-Host "[pack] Verified portable archive: $ZipPath"
    foreach ($entry in $entries) {
        Write-Host ("  {0,-48} {1,12:N0} bytes" -f ($entry.FullName -replace '\\', '/'), $entry.Length)
    }
    $zipSize = (Get-Item -LiteralPath $ZipPath).Length
    Write-Host ("[pack] Total archive size: {0:N0} bytes ({1:N2} MB)" -f $zipSize, ($zipSize / 1MB))
} finally {
    $zip.Dispose()
}
