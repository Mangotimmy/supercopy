@echo off
rem install.cmd - runs install.ps1 regardless of the PowerShell execution policy.
rem
rem Windows blocks unsigned .ps1 files by default ("this script is not digitally signed"), which is
rem why running install.ps1 directly appears to "not work". This launcher passes -ExecutionPolicy
rem Bypass for this one process only; nothing machine-wide is changed.
setlocal
set "SCRIPT=%~dp0install.ps1"
where pwsh.exe >nul 2>nul
if %errorlevel%==0 (
  pwsh -NoProfile -ExecutionPolicy Bypass -File "%SCRIPT%" %*
) else (
  powershell -NoProfile -ExecutionPolicy Bypass -File "%SCRIPT%" %*
)
set "CODE=%errorlevel%"
if not "%CODE%"=="0" (
  echo.
  echo install.cmd: the installer exited with code %CODE%.
  timeout /t 20 >nul
)
exit /b %CODE%
