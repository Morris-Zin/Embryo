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
    echo ERROR: Could not locate vcvars64.bat for Visual Studio / BuildTools. 1>&2
    exit /b 1
)

call "%VCVARS%" >nul
set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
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
