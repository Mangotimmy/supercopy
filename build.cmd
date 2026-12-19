@echo off
rem build.cmd - runs build.ps1 despite the default PowerShell execution policy.
rem
rem Windows refuses to run unsigned .ps1 files ("this script is not digitally signed"). This
rem launcher passes -ExecutionPolicy Bypass for this process only; nothing machine-wide changes.
setlocal
set "SCRIPT=%~dp0build.ps1"
where pwsh.exe >nul 2>nul
if %errorlevel%==0 (
  pwsh -NoProfile -ExecutionPolicy Bypass -File "%SCRIPT%" -SkipTests %*
) else (
  powershell -NoProfile -ExecutionPolicy Bypass -File "%SCRIPT%" -Arch all -SkipTests %*
)
set "CODE=%errorlevel%"
if not "%CODE%"=="0" (
  echo.
  echo build.cmd: exited with code %CODE%.
  timeout /t 20 >nul
)
exit /b %CODE%
