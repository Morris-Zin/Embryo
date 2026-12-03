@echo off
setlocal
set "VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
set "VCVARS="
if exist "%VSWHERE%" (
    for /f "usebackq delims=" %%I in (`"%VSWHERE%" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do (
        if exist "%%I\VC\Auxiliary\Build\vcvars64.bat" set "VCVARS=%%I\VC\Auxiliary\Build\vcvars64.bat"
    )
)
if not defined VCVARS (
    echo ERROR: Could not locate vcvars64.bat for Visual Studio or Build Tools. 1>&2
    exit /b 1
)
call "%VCVARS%" >nul || exit /b 1
set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
%*
exit /b %ERRORLEVEL%
