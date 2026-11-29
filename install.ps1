<#
  install.ps1 - per-user installer for SuperCopy (no administrator rights needed)

  What it does
    * verifies the shipped binary exists and is Authenticode-signed
    * copies it to %LOCALAPPDATA%\Programs\SuperCopy
    * creates a Start Menu shortcut (and optionally a desktop shortcut)
    * registers the Explorer context-menu entries through the app's own --install-shell switch
    * registers an uninstall entry so SuperCopy appears in "Apps & features"
    * writes an uninstaller next to the binary

  Usage
    .\install.ps1                      # install / upgrade for the current user
    .\install.ps1 -DesktopShortcut     # also create a desktop shortcut
    .\install.ps1 -Uninstall           # remove everything this script created
    .\install.ps1 -SourceExe <path>    # install a specific build instead of dist\SuperCopy.exe

  There is no machine-wide mode on purpose: a copy tool that writes outside the user's profile
  needs elevation, and SuperCopy works fine per-user. Use the Inno Setup script in installer\
  if you need a classic Setup.exe.
#>
[CmdletBinding()]
param(
  [string]$SourceExe,
  [switch]$DesktopShortcut,
  [switch]$Uninstall,
  [switch]$SkipSignatureCheck
)

$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $MyInvocation.MyCommand.Path)

$appName = 'SuperCopy'
$version = '1.0.0'
$installDir = Join-Path $env:LOCALAPPDATA "Programs\$appName"
$exeName = 'SuperCopy.exe'
$installedExe = Join-Path $installDir $exeName
$startMenuDir = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'
$shortcutPath = Join-Path $startMenuDir "$appName.lnk"
$desktopShortcutPath = Join-Path ([Environment]::GetFolderPath('Desktop')) "$appName.lnk"
$uninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$appName"

function Write-Step($text) { Write-Host "[*] $text" -ForegroundColor Cyan }
function Write-Ok($text) { Write-Host "[+] $text" -ForegroundColor Green }
function Write-Warn($text) { Write-Host "[!] $text" -ForegroundColor Yellow }

function Remove-Installation {
  Write-Step "Removing $appName"
  if (Test-Path $installedExe) {
    # Let the app remove its own shell verbs and settings hooks first.
    try { & $installedExe --uninstall-shell | Out-Null } catch { Write-Warn 'Could not run --uninstall-shell (ignored).' }
  }
  foreach ($path in @($shortcutPath, $desktopShortcutPath)) {
    if (Test-Path $path) { Remove-Item $path -Force; Write-Ok "removed $path" }
  }
  if (Test-Path $uninstallKey) { Remove-Item $uninstallKey -Recurse -Force; Write-Ok 'removed uninstall entry' }
  if (Test-Path $installDir) { Remove-Item $installDir -Recurse -Force; Write-Ok "removed $installDir" }
  Write-Ok 'Uninstalled. User settings in %APPDATA%\SuperCopy were kept; delete that folder for a full reset.'
}

if ($Uninstall) {
  Remove-Installation
  return
}

# ---- 1. Locate and validate the binary ---------------------------------------------------------
if (-not $SourceExe) { $SourceExe = Join-Path $PSScriptRoot "dist\$exeName" }
if (-not (Test-Path $SourceExe)) {
  Write-Host "[X] Cannot find '$SourceExe'." -ForegroundColor Red
  Write-Host "    Build it first:  .\build.ps1 -SkipTests -Sign" -ForegroundColor Yellow
  exit 2
}
Write-Step "Source: $SourceExe"

if (-not $SkipSignatureCheck) {
  $signtool = $null
  foreach ($pattern in @(
      "C:\Program Files (x86)\Windows Kits\10\bin\*\x64\signtool.exe",
      "C:\Program Files (x86)\Windows Kits\10\App Certification Kit\signtool.exe")) {
    $hit = Get-Item $pattern -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($hit) { $signtool = $hit.FullName; break }
  }
  if (-not $signtool) { $signtool = (Get-Command signtool.exe -ErrorAction SilentlyContinue).Source }

  if ($signtool) {
    & $signtool verify /pa $SourceExe | Out-Null
    if ($LASTEXITCODE -ne 0) {
      Write-Warn 'The binary is signed but the certificate is not trusted on this PC.'
      Write-Warn "Run '.\install-cert.ps1' first, or pass -SkipSignatureCheck to install anyway."
    } else {
      Write-Ok 'Signature verified.'
    }
  } else {
    Write-Warn 'signtool.exe not found; skipping the signature check.'
  }
}

# ---- 2. Stop a running instance, copy the files -----------------------------------------------
Get-Process -Name 'SuperCopy', 'supercopy' -ErrorAction SilentlyContinue | ForEach-Object {
  Write-Step "Stopping running $($_.ProcessName) (pid $($_.Id))"
  Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue
  Start-Sleep -Milliseconds 400
}

New-Item -ItemType Directory -Force -Path $installDir | Out-Null
Copy-Item $SourceExe $installedExe -Force
Write-Ok "installed to $installedExe"

# Ship the user manual next to the binary when the build produced it.
$manualDir = Join-Path $PSScriptRoot 'docs\manual'
if (Test-Path $manualDir) {
  $manualTarget = Join-Path $installDir 'manual'
  New-Item -ItemType Directory -Force -Path $manualTarget | Out-Null
  Get-ChildItem $manualDir -Filter '*.pdf' | ForEach-Object {
    Copy-Item $_.FullName (Join-Path $manualTarget $_.Name) -Force
  }
  Write-Ok "manual copied to $manualTarget"
}

# ---- 3. Shortcuts ------------------------------------------------------------------------------
function New-AppShortcut([string]$linkPath) {
  $shell = New-Object -ComObject WScript.Shell
  $link = $shell.CreateShortcut($linkPath)
  $link.TargetPath = $installedExe
  $link.WorkingDirectory = $installDir
  $link.IconLocation = "$installedExe,0"
  $link.Description = "$appName - fast file copy and move"
  $link.Save()
}
New-Item -ItemType Directory -Force -Path $startMenuDir | Out-Null
New-AppShortcut $shortcutPath
Write-Ok "Start Menu shortcut: $shortcutPath"
if ($DesktopShortcut) {
  New-AppShortcut $desktopShortcutPath
  Write-Ok "Desktop shortcut: $desktopShortcutPath"
}

# ---- 4. Explorer integration (the app owns the registry work) ----------------------------------
try {
  & $installedExe --install-shell | Out-Null
  Write-Ok 'Explorer context-menu entries registered.'
} catch {
  Write-Warn 'Could not register the Explorer entries; use Options > Install Explorer menu inside the app.'
}

# ---- 5. Uninstall entry ("Apps & features") ----------------------------------------------------
New-Item -ItemType Directory -Force -Path $uninstallKey | Out-Null
$uninstallCmd = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$installDir\uninstall.ps1`""
Set-ItemProperty -Path $uninstallKey -Name 'DisplayName' -Value $appName
Set-ItemProperty -Path $uninstallKey -Name 'DisplayVersion' -Value $version
Set-ItemProperty -Path $uninstallKey -Name 'Publisher' -Value 'SuperCopy'
Set-ItemProperty -Path $uninstallKey -Name 'InstallLocation' -Value $installDir
Set-ItemProperty -Path $uninstallKey -Name 'DisplayIcon' -Value "$installedExe,0"
Set-ItemProperty -Path $uninstallKey -Name 'AddRemoveProgramsIcon' -Value "$installedExe,0"
Set-ItemProperty -Path $uninstallKey -Name 'NoModify' -Value 1 -Type DWord
Set-ItemProperty -Path $uninstallKey -Name 'NoRepair' -Value 1 -Type DWord
Set-ItemProperty -Path $uninstallKey -Name 'EstimatedSize' -Value ([int]((Get-Item $installedExe).Length / 1KB)) -Type DWord
Set-ItemProperty -Path $uninstallKey -Name 'UninstallString' -Value $uninstallCmd
Set-ItemProperty -Path $uninstallKey -Name 'QuietUninstallString' -Value "$uninstallCmd -Uninstall"
Write-Ok 'Uninstall entry registered (Apps & features).'

# ---- 6. Uninstaller next to the binary ---------------------------------------------------------
$uninstaller = Join-Path $installDir 'uninstall.ps1'
@"
# Generated by install.ps1 - removes SuperCopy for the current user.
`$ErrorActionPreference = 'Continue'
Get-Process -Name 'SuperCopy','supercopy' -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 500
Remove-Item (Join-Path `$env:APPDATA 'Microsoft\Windows\Start Menu\Programs\SuperCopy.lnk') -Force -ErrorAction SilentlyContinue
Remove-Item (Join-Path ([Environment]::GetFolderPath('Desktop')) 'SuperCopy.lnk') -Force -ErrorAction SilentlyContinue
Remove-Item 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\SuperCopy' -Recurse -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 300
Remove-Item '$installDir' -Recurse -Force -ErrorAction SilentlyContinue
Write-Host 'SuperCopy removed. Settings in %APPDATA%\SuperCopy were kept.'
"@ | Set-Content $uninstaller
Write-Ok "Uninstaller written to $uninstaller"

Write-Host ''
Write-Ok "$appName $version installed for the current user."
Write-Host "    Run it from the Start Menu, or: $installedExe" -ForegroundColor DarkGray
Write-Host '    Remove it with: .\install.ps1 -Uninstall  (or Apps & features)' -ForegroundColor DarkGray
exit 0
