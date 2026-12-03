@echo off
setlocal
set "VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
set "VCVARS="

if exist "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat" (
    set "VCVARS=C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
) else if exist "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat" (
    set "VCVARS=C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat"
) else if exist "C:\Program Files\Microsoft Visual Studio\2022\Professional\VC\Auxiliary\Build\vcvars64.bat" (
    set "VCVARS=C:\Program Files\Microsoft Visual Studio\2022\Professional\VC\Auxiliary\Build\vcvars64.bat"
) else if exist "C:\Program Files\Microsoft Visual Studio\2022\Enterprise\VC\Auxiliary\Build\vcvars64.bat" (
    set "VCVARS=C:\Program Files\Microsoft Visual Studio\2022\Enterprise\VC\Auxiliary\Build\vcvars64.bat"
) else if exist "%VSWHERE%" (
    for /f "usebackq delims=" %%I in (`"%VSWHERE%" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do (
        if exist "%%I\VC\Auxiliary\Build\vcvars64.bat" set "VCVARS=%%I\VC\Auxiliary\Build\vcvars64.bat"
    )
)
if not defined VCVARS (
    echo ERROR: Could not locate vcvars64.bat for Visual Studio or Build Tools. 1>&2
    exit /b 1
)
rem Keep Visual Studio's background telemetry process from holding the checkout open.
set "VSCMD_SKIP_SENDTELEMETRY=1"
for %%I in ("%VSWHERE%") do set "PATH=%%~dpI;%PATH%"
call "%VCVARS%" >nul || exit /b 1
set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
if not defined RUSTC_WRAPPER if not "%KHITMEE_NO_SCCACHE%"=="1" (
    where sccache.exe >nul 2>&1 && set "RUSTC_WRAPPER=sccache.exe"
)
if /i "%RUSTC_WRAPPER%"=="sccache.exe" (
    if not defined SCCACHE_DIR if exist "D:\khitmee-sccache\" set "SCCACHE_DIR=D:\khitmee-sccache"
    if not defined SCCACHE_DIR set "SCCACHE_DIR=%LOCALAPPDATA%\Khitmee\sccache"
    if not defined SCCACHE_CACHE_SIZE set "SCCACHE_CACHE_SIZE=2G"
    if not defined SCCACHE_BASEDIRS for %%I in ("%~dp0.") do set "SCCACHE_BASEDIRS=%%~fI"
    if not defined SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS set "SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS=CARGO_MANIFEST_DIR,CARGO_MANIFEST_PATH"
    if not defined SCCACHE_ALLOW_INCREMENTAL set "SCCACHE_ALLOW_INCREMENTAL=1"
)
if exist "C:\Program Files\OpenSSL-Win64" (
    set "OPENSSL_DIR=C:\Program Files\OpenSSL-Win64"
    set "OPENSSL_INCLUDE_DIR=C:\Program Files\OpenSSL-Win64\include"
    if exist "C:\Program Files\OpenSSL-Win64\lib\VC\x64\MD\libcrypto.lib" (
        set "OPENSSL_LIB_DIR=C:\Program Files\OpenSSL-Win64\lib\VC\x64\MD"
        set "LIB=C:\Program Files\OpenSSL-Win64\lib\VC\x64\MD;%LIB%"
    ) else if exist "C:\Program Files\OpenSSL-Win64\lib\libcrypto.lib" (
        set "OPENSSL_LIB_DIR=C:\Program Files\OpenSSL-Win64\lib"
        set "LIB=C:\Program Files\OpenSSL-Win64\lib;%LIB%"
    )
    if exist "C:\Program Files\OpenSSL-Win64\bin" (
        set "PATH=C:\Program Files\OpenSSL-Win64\bin;%PATH%"
    )
)
%*
exit /b %ERRORLEVEL%
