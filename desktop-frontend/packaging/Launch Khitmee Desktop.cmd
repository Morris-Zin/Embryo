@echo off
setlocal
cd /d "%~dp0"
set "PATH=%~dp0;%PATH%"

rem khitmee.env is optional automation input only. The portable bundle never includes it.
if exist "%~dp0khitmee.env" (
    for /f "usebackq eol=# tokens=1,* delims==" %%A in ("%~dp0khitmee.env") do (
        if not "%%~A"=="" set "%%~A=%%~B"
    )
)

start "" /D "%~dp0" "%~dp0khitmee-desktop.exe" %*
endlocal
