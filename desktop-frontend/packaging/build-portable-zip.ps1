<#
.SYNOPSIS
    Build and package the deterministic portable Windows x64 zip distribution for Khitmee Desktop.

.DESCRIPTION
    1. Configures OpenSSL environment variables (OPENSSL_DIR, OPENSSL_LIB_DIR, OPENSSL_INCLUDE_DIR).
    2. Runs `cargo build --release --locked -p khitmee-desktop` using `cargo-msvc.cmd`
       (or `vcvars64.bat` fallback) unless -SkipBuild is specified.
    3. Inspects the executable's import table with dumpbin and stages only required non-system
       runtime DLLs. Khitmee uses Slint's software renderer, so there are no renderer/GPU DLLs.
    4. Stages khitmee-desktop.exe, runtime DLLs, the app icon, README.txt, and
       "Launch Khitmee Desktop.cmd" into desktop-frontend/dist/<OutputName>/.
    5. Creates desktop-frontend/dist/<OutputName>.zip deterministically: ordinal-sorted entries,
       fixed DOS timestamps, and no build timestamps in packaged text. The archive never contains
       khitmee.env or credentials.
#>
[CmdletBinding()]
param(
    [switch]$SkipBuild,
    [string]$OpenSslDir = $(if ($env:OPENSSL_DIR) { $env:OPENSSL_DIR } else { "C:\Program Files\OpenSSL-Win64" }),
    [string]$Profile = "release",
    [string]$OutputName = "Khitmee-Desktop-win64",
    # R14.2: 20.17 MiB baseline + 25% = 25.2125 MiB.
    [Int64]$MaxZipBytes = 26437222
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$PackagingRoot = $PSScriptRoot
$DesktopRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$DistRoot = Join-Path $DesktopRoot "dist"
$StageDir = Join-Path $DistRoot $OutputName
$ZipPath = Join-Path $DistRoot "$OutputName.zip"
$CargoMsvc = Join-Path $DesktopRoot "cargo-msvc.cmd"
$AssetsDir = Join-Path $DesktopRoot "crates\khitmee-desktop\assets"

function Find-VsInstallation {
    $vswhere = $null
    if (${env:ProgramFiles(x86)}) {
        $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
    }
    if ($vswhere -and (Test-Path -LiteralPath $vswhere)) {
        $installation = @(& $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null | Select-Object -First 1)
        if ($installation.Count -gt 0 -and $installation[0]) {
            return $installation[0]
        }
    }

    foreach ($root in @("C:\Program Files (x86)\Microsoft Visual Studio\2022", "C:\Program Files\Microsoft Visual Studio\2022")) {
        foreach ($edition in @("BuildTools", "Community", "Professional", "Enterprise")) {
            $candidate = Join-Path $root $edition
            if (Test-Path -LiteralPath (Join-Path $candidate "VC\Auxiliary\Build\vcvars64.bat")) {
                return $candidate
            }
        }
    }
    return $null
}

function Find-VcVars64 {
    $installation = Find-VsInstallation
    if ($installation) {
        $candidate = Join-Path $installation "VC\Auxiliary\Build\vcvars64.bat"
        if (Test-Path -LiteralPath $candidate) {
            return $candidate
        }
    }
    return $null
}

function Find-DumpBin {
    $command = Get-Command dumpbin.exe -ErrorAction SilentlyContinue
    if ($command) {
        return $command.Source
    }

    $installation = Find-VsInstallation
    if (-not $installation) {
        return $null
    }
    $msvcRoot = Join-Path $installation "VC\Tools\MSVC"
    if (-not (Test-Path -LiteralPath $msvcRoot)) {
        return $null
    }
    $versions = @(Get-ChildItem -LiteralPath $msvcRoot -Directory | Sort-Object -Property Name -Descending)
    foreach ($version in $versions) {
        $candidate = Join-Path $version.FullName "bin\Hostx64\x64\dumpbin.exe"
        if (Test-Path -LiteralPath $candidate) {
            return $candidate
        }
    }
    return $null
}

function Get-ImportedDlls {
    param([Parameter(Mandatory)][string]$ExePath)

    $dumpbin = Find-DumpBin
    if (-not $dumpbin) {
        throw "dumpbin.exe was not found; cannot inspect runtime DLL imports for $ExePath."
    }

    $output = @(& $dumpbin /nologo /dependents $ExePath)
    if ($LASTEXITCODE -ne 0) {
        throw "dumpbin /dependents failed for $ExePath with exit code $LASTEXITCODE."
    }

    $dlls = New-Object System.Collections.Generic.List[string]
    $inDependencies = $false
    foreach ($line in $output) {
        if ($line -match "Image has the following dependencies") {
            $inDependencies = $true
            continue
        }
        if (-not $inDependencies) {
            continue
        }
        $trimmed = $line.Trim()
        if ($trimmed -match "^[A-Za-z0-9_.+-]+\.dll$") {
            if (-not $dlls.Contains($trimmed)) {
                $dlls.Add($trimmed)
            }
        } elseif ($dlls.Count -gt 0 -and [string]::IsNullOrWhiteSpace($trimmed)) {
            break
        }
    }

    if ($dlls.Count -eq 0) {
        throw "Unable to parse any DLL imports from dumpbin output for $ExePath."
    }
    return @($dlls)
}

function Test-WindowsSystemDll {
    param([Parameter(Mandatory)][string]$Name)

    $lower = $Name.ToLowerInvariant()
    if ($lower.StartsWith("api-ms-win-") -or $lower.StartsWith("ext-ms-win-")) {
        return $true
    }
    $systemDlls = @(
        "advapi32.dll", "bcrypt.dll", "bcryptprimitives.dll", "combase.dll", "comctl32.dll",
        "comdlg32.dll", "crypt32.dll", "cryptbase.dll", "dnsapi.dll", "dwmapi.dll", "dwrite.dll",
        "gdi32.dll", "gdi32full.dll", "imm32.dll", "iphlpapi.dll", "kernel32.dll", "msctf.dll", "msvcrt.dll",
        "mswsock.dll", "netapi32.dll", "ntdll.dll", "ole32.dll", "oleaut32.dll", "opengl32.dll",
        "powrprof.dll", "rpcrt4.dll", "secur32.dll", "shell32.dll", "shlwapi.dll", "ucrtbase.dll",
        "uiautomationcore.dll", "user32.dll", "userenv.dll", "uxtheme.dll", "version.dll", "winmm.dll",
        "ws2_32.dll", "wsock32.dll"
    )
    return $systemDlls -contains $lower
}

function Test-VisualCppRuntimeDll {
    param([Parameter(Mandatory)][string]$Name)
    return $Name -imatch "^(msvcp\d+(_atomic_wait)?|vcruntime\d+(_\d+)?)\.dll$"
}

function Find-VisualCppRuntimeDll {
    param([Parameter(Mandatory)][string]$Name)

    $installation = Find-VsInstallation
    if (-not $installation) {
        throw "$Name is required by the executable, but Visual Studio was not found for the redistributable CRT."
    }
    $redistRoot = Join-Path $installation "VC\Redist\MSVC"
    $versions = @(Get-ChildItem -LiteralPath $redistRoot -Directory -ErrorAction SilentlyContinue | Sort-Object -Property Name -Descending)
    foreach ($version in $versions) {
        $x64Root = Join-Path $version.FullName "x64"
        $crtDirs = @(Get-ChildItem -LiteralPath $x64Root -Directory -Filter "Microsoft.VC*.CRT" -ErrorAction SilentlyContinue)
        foreach ($crtDir in $crtDirs) {
            $candidate = Join-Path $crtDir.FullName $Name
            if (Test-Path -LiteralPath $candidate) {
                return Get-Item -LiteralPath $candidate
            }
        }
    }
    throw "$Name is required by the executable, but it was not found under $redistRoot."
}

function Resolve-RuntimeDlls {
    param(
        [Parameter(Mandatory)][string]$ExePath,
        [Parameter(Mandatory)][string]$OpenSslBinDir
    )

    $imported = @(Get-ImportedDlls -ExePath $ExePath)
    Write-Host "[pack] Executable imports: $($imported -join ', ')"

    $runtime = New-Object System.Collections.Generic.List[object]
    $seen = New-Object System.Collections.Generic.HashSet[string]([System.StringComparer]::OrdinalIgnoreCase)
    $unexpected = New-Object System.Collections.Generic.List[string]

    foreach ($name in $imported) {
        if (Test-WindowsSystemDll -Name $name) {
            continue
        }

        $file = $null
        if ($name -imatch "^lib(crypto|ssl)(-.+)?\.dll$") {
            $candidate = Join-Path $OpenSslBinDir $name
            if (-not (Test-Path -LiteralPath $candidate)) {
                throw "Required OpenSSL runtime $name was not found in $OpenSslBinDir."
            }
            $file = Get-Item -LiteralPath $candidate
        } elseif (Test-VisualCppRuntimeDll -Name $name) {
            $file = Find-VisualCppRuntimeDll -Name $name
        } else {
            $unexpected.Add($name)
            continue
        }

        if ($seen.Add($file.Name)) {
            $runtime.Add($file)
        }
    }

    if ($unexpected.Count -gt 0) {
        throw "Unexpected non-system runtime DLL imports: $($unexpected -join ', '). Update packaging deliberately; do not ship extra DLLs blindly."
    }

    return $runtime.ToArray()
}

function Write-Utf8NoBom {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Content
    )
    [System.IO.File]::WriteAllText($Path, $Content, [System.Text.UTF8Encoding]::new($false))
}

function Write-DeterministicZip {
    param(
        [Parameter(Mandatory)][string]$StageDir,
        [Parameter(Mandatory)][string]$ZipPath,
        [Parameter(Mandatory)][string]$RootName
    )

    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    if (Test-Path -LiteralPath $ZipPath) {
        Remove-Item -LiteralPath $ZipPath -Force
    }

    $fixedTimestamp = [DateTimeOffset]::new(1980, 1, 1, 0, 0, 0, [TimeSpan]::Zero)
    $fileStream = [System.IO.File]::Open($ZipPath, [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::ReadWrite, [System.IO.FileShare]::None)
    try {
        $archive = [System.IO.Compression.ZipArchive]::new($fileStream, [System.IO.Compression.ZipArchiveMode]::Create)
        try {
            $rootEntry = $archive.CreateEntry("$RootName/")
            $rootEntry.LastWriteTime = $fixedTimestamp

            $items = New-Object System.Collections.Generic.List[object]
            foreach ($file in @(Get-ChildItem -LiteralPath $StageDir -Recurse -File)) {
                $relative = $file.FullName.Substring($StageDir.Length).TrimStart('\', '/') -replace '\\', '/'
                $items.Add([PSCustomObject]@{
                    EntryName = "$RootName/$relative"
                    FullName = $file.FullName
                })
            }
            $items = @($items | Sort-Object -Property EntryName -CaseSensitive)

            foreach ($item in $items) {
                $entry = $archive.CreateEntry($item.EntryName, [System.IO.Compression.CompressionLevel]::Optimal)
                $entry.LastWriteTime = $fixedTimestamp
                $sourceStream = [System.IO.File]::OpenRead($item.FullName)
                try {
                    $entryStream = $entry.Open()
                    try {
                        $sourceStream.CopyTo($entryStream)
                    } finally {
                        $entryStream.Dispose()
                    }
                } finally {
                    $sourceStream.Dispose()
                }
            }
        } finally {
            $archive.Dispose()
        }
    } finally {
        $fileStream.Dispose()
    }
}

# 1. Configure OpenSSL environment for the SQLCipher crypto provider used at build time.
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

# 2. Build khitmee-desktop unless the caller already produced the one allowed release build.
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
            & $CargoMsvc "cargo" @cargoArgs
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

# 3. Validate the compiled executable and inspect the runtime DLLs it actually imports.
$ExePath = Join-Path $DesktopRoot "target\$Profile\khitmee-desktop.exe"
if (-not (Test-Path -LiteralPath $ExePath)) {
    throw "Expected executable not found: $ExePath"
}
if (-not (Test-Path -LiteralPath $OpenSslBinDir)) {
    throw "OpenSSL bin directory not found: $OpenSslBinDir"
}

$RuntimeDlls = @(Resolve-RuntimeDlls -ExePath $ExePath -OpenSslBinDir $OpenSslBinDir)
if ($RuntimeDlls.Count -eq 0) {
    Write-Host "[pack] No redistributable runtime DLLs are imported."
} else {
    Write-Host "[pack] Required runtime DLLs: $(($RuntimeDlls | ForEach-Object { $_.Name }) -join ', ')"
}

# 4. Stage the portable directory explicitly. No directory copy is used, so khitmee.env,
# build output, screenshots, and local automation files cannot leak into the archive.
New-Item -ItemType Directory -Path $DistRoot -Force | Out-Null
if (Test-Path -LiteralPath $StageDir) {
    Remove-Item -LiteralPath $StageDir -Recurse -Force
}
New-Item -ItemType Directory -Path $StageDir -Force | Out-Null

Copy-Item -LiteralPath $ExePath -Destination (Join-Path $StageDir "khitmee-desktop.exe") -Force
foreach ($dll in $RuntimeDlls) {
    Copy-Item -LiteralPath $dll.FullName -Destination (Join-Path $StageDir $dll.Name) -Force
}

$IcoPath = Join-Path $AssetsDir "khitmee.ico"
if (-not (Test-Path -LiteralPath $IcoPath)) {
    throw "Application icon not found: $IcoPath"
}
Copy-Item -LiteralPath $IcoPath -Destination (Join-Path $StageDir "khitmee.ico") -Force

$LauncherSource = Join-Path $PackagingRoot "Launch Khitmee Desktop.cmd"
if (-not (Test-Path -LiteralPath $LauncherSource)) {
    throw "Launcher template not found: $LauncherSource"
}
Copy-Item -LiteralPath $LauncherSource -Destination (Join-Path $StageDir "Launch Khitmee Desktop.cmd") -Force

$ShortcutSource = Join-Path $PackagingRoot "Install Start Menu Shortcut.ps1"
if (-not (Test-Path -LiteralPath $ShortcutSource)) {
    throw "Start Menu shortcut installer not found: $ShortcutSource"
}
Copy-Item -LiteralPath $ShortcutSource -Destination (Join-Path $StageDir "Install Start Menu Shortcut.ps1") -Force

$ReadmeTemplatePath = Join-Path $PackagingRoot "README.txt"
if (-not (Test-Path -LiteralPath $ReadmeTemplatePath)) {
    throw "README template not found: $ReadmeTemplatePath"
}
$runtimeLines = if ($RuntimeDlls.Count -eq 0) {
    "  - (no redistributable runtime DLLs required)"
} else {
    ($RuntimeDlls | Sort-Object -Property Name | ForEach-Object { "  - $($_.Name)" }) -join "`n"
}
$readme = [System.IO.File]::ReadAllText($ReadmeTemplatePath, [System.Text.UTF8Encoding]::new($false))
$readme = $readme.Replace("{{RUNTIME_DLLS}}", $runtimeLines)
$readme = $readme.Replace("`r`n", "`n").Replace("`n", "`r`n")
Write-Utf8NoBom -Path (Join-Path $StageDir "README.txt") -Content $readme

# 5. Create the deterministic portable ZIP archive.
Write-DeterministicZip -StageDir $StageDir -ZipPath $ZipPath -RootName $OutputName

# 6. Verify archive contents, credential exclusions, determinism metadata, and the R14.2 size budget.
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [System.IO.Compression.ZipFile]::OpenRead($ZipPath)
try {
    $entries = @($zip.Entries)
    $names = @($entries | ForEach-Object { $_.FullName -replace '\\', '/' })

    $requiredExact = @(
        "$OutputName/khitmee-desktop.exe",
        "$OutputName/Launch Khitmee Desktop.cmd",
        "$OutputName/Install Start Menu Shortcut.ps1",
        "$OutputName/README.txt",
        "$OutputName/khitmee.ico"
    )
    foreach ($req in $requiredExact) {
        if ($names -notcontains $req) {
            throw "Archive verification failed: missing required entry '$req'."
        }
    }

    foreach ($dll in $RuntimeDlls) {
        $expected = "$OutputName/$($dll.Name)"
        if ($names -notcontains $expected) {
            throw "Archive verification failed: missing required runtime DLL '$expected'."
        }
    }

    $forbidden = @($names | Where-Object {
        $lower = $_.ToLowerInvariant()
        $lower.EndsWith("/khitmee.env") -or $lower.EndsWith(".env") -or
        $lower.Contains("/target/") -or $lower.EndsWith(".png") -or $lower.EndsWith(".zip")
    })
    if ($forbidden.Count -gt 0) {
        throw "Archive verification failed: forbidden entries present: $($forbidden -join ', ')"
    }

    $exeEntry = $entries | Where-Object { ($_.FullName -replace '\\', '/') -eq "$OutputName/khitmee-desktop.exe" } | Select-Object -First 1
    if ($exeEntry.Length -le 0) {
        throw "Archive verification failed: khitmee-desktop.exe is empty."
    }

    # ZIP stores a timezone-less DOS clock. .NET reads that clock back with the machine's
    # local offset, so compare the clock value rather than the DateTimeOffset instant.
    $nonFixedDates = @($entries | Where-Object { $_.LastWriteTime.DateTime -ne [DateTime]::new(1980, 1, 1) })
    if ($nonFixedDates.Count -gt 0) {
        throw "Archive verification failed: ZIP timestamps are not deterministic."
    }

    Write-Host ""
    Write-Host "[pack] Verified deterministic portable archive: $ZipPath"
    foreach ($entry in @($entries | Sort-Object -Property FullName -CaseSensitive)) {
        Write-Host ("  {0,-52} {1,12:N0} bytes" -f ($entry.FullName -replace '\\', '/'), $entry.Length)
    }
} finally {
    $zip.Dispose()
}

$zipSize = (Get-Item -LiteralPath $ZipPath).Length
$zipHash = (Get-FileHash -LiteralPath $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
Write-Host ("[pack] Archive size: {0:N0} bytes ({1:N2} MiB); budget: {2:N0} bytes ({3:N4} MiB)" -f $zipSize, ($zipSize / 1MB), $MaxZipBytes, ($MaxZipBytes / 1MB))
Write-Host "[pack] Archive SHA256: $zipHash"
if ($zipSize -gt $MaxZipBytes) {
    throw "Archive exceeds the R14.2 size budget by $($zipSize - $MaxZipBytes) bytes."
}
Write-Host ("[pack] Size budget OK: {0:N2}% of limit used" -f (100.0 * $zipSize / $MaxZipBytes))
