@echo off
rem sign.cmd - runs sign.ps1 despite the default PowerShell execution policy.
rem
rem Windows refuses to run unsigned .ps1 files ("this script is not digitally signed"). This
rem launcher passes -ExecutionPolicy Bypass for this process only; nothing machine-wide changes.
setlocal
set "SCRIPT=%~dp0sign.ps1"
where pwsh.exe >nul 2>nul
if %errorlevel%==0 (
  pwsh -NoProfile -ExecutionPolicy Bypass -File "%SCRIPT%" %*
) else (
  powershell -NoProfile -ExecutionPolicy Bypass -File "%SCRIPT%" %*
)
set "CODE=%errorlevel%"
if not "%CODE%"=="0" (
  echo.
  echo sign.cmd: exited with code %CODE%.
  timeout /t 20 >nul
)
exit /b %CODE%
