@echo off
rem Builds dist\DuplicateVideoFinderV2.exe (release). Returns at once when stdin is nul:
rem   cmd /s /c ""<repo>\build.bat" < nul > "<log>" 2>&1"
setlocal
cd /d "%~dp0"

cargo build --release -p dvf-app
set "RC=%ERRORLEVEL%"
if not "%RC%"=="0" goto :failed

if not exist "dist" mkdir "dist"
copy /y "target\release\DuplicateVideoFinderV2.exe" "dist\DuplicateVideoFinderV2.exe" >nul
if errorlevel 1 (
    echo error: cannot copy the exe to dist\
    set "RC=1"
    goto :failed
)
for %%F in ("dist\DuplicateVideoFinderV2.exe") do (
    echo built: %%~fF
    echo size:  %%~zF bytes
)
exit /b 0

:failed
echo build failed with exit code %RC%
rem Waits only in an interactive console; with stdin from nul the pause returns at once.
pause
exit /b %RC%
