<#
  install.ps1 - per-user builder & installer for SuperCopy (no administrator rights needed)

  Modes (-Mode Fast | Normal | HighSafety):
    * Fast       - Fastest build + install (build.ps1 -SkipTests -NoBump, skips signature check & PDF manual)
    * Normal     - Default balanced release build + targeted tests + standard install
    * HighSafety - Full release build + full test suite + SHA-256 checksum verification +
                   strict Authenticode signature check + automatic backup & rollback on --self-check failure

  Usage:
    .\install.ps1                        # interactive mode picker (defaults to Normal)
    .\install.ps1 -Mode Fast             # fastest dev/update build + install
    .\install.ps1 -Mode Normal           # balanced release build + targeted tests + install
    .\install.ps1 -Mode HighSafety       # full verification + checksum + backup/rollback install
    .\install.ps1 -Mode Fast -NoBuild    # install existing dist\SuperCopy.exe without rebuilding
    .\install.ps1 -DesktopShortcut       # also create a desktop shortcut
    .\install.ps1 -Uninstall             # remove everything this script created
    .\install.ps1 -SourceExe <path>      # install a specific binary instead of dist\SuperCopy.exe
#>
[CmdletBinding()]
param(
  [ValidateSet('', 'Fast', 'Normal', 'HighSafety')]
  [string]$Mode = '',
  [string]$SourceExe,
  [switch]$NoBuild,
  [switch]$DesktopShortcut,
  [switch]$Uninstall,
  [switch]$SkipSignatureCheck
)

$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $MyInvocation.MyCommand.Path)

$appName = 'SuperCopy'
$version = '1.0.31'
$cargoToml = Join-Path $PSScriptRoot 'Cargo.toml'
if (Test-Path $cargoToml) {
  $verMatch = Select-String -Path $cargoToml -Pattern '^\s*version\s*=\s*"([^"]+)"' | Select-Object -First 1
  if ($verMatch) { $version = $verMatch.Matches[0].Groups[1].Value }
}

$installDir = Join-Path $env:LOCALAPPDATA "Programs\$appName"
$exeName = 'SuperCopy.exe'
$installedExe = Join-Path $installDir $exeName
$backupExe = Join-Path $installDir "$exeName.bak"
$startMenuDir = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'
$shortcutPath = Join-Path $startMenuDir "$appName.lnk"
$desktopShortcutPath = Join-Path ([Environment]::GetFolderPath('Desktop')) "$appName.lnk"
$uninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$appName"

function Write-Step($text) { Write-Host "[*] $text" -ForegroundColor Cyan }
function Write-Ok($text) { Write-Host "[+] $text" -ForegroundColor Green }
function Write-Warn($text) { Write-Host "[!] $text" -ForegroundColor Yellow }
function Write-Err($text) { Write-Host "[X] $text" -ForegroundColor Red }

function Remove-Installation {
  Write-Step "Removing $appName"
  if (Test-Path $installedExe) {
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

# ---- 0. Select Build + Install Mode (Fast / Normal / HighSafety) ------------------------------
if ([string]::IsNullOrWhiteSpace($Mode)) {
  if ([Environment]::UserInteractive -and -not $SourceExe) {
    Write-Host ''
    Write-Host "SuperCopy $version Build & Install Mode:" -ForegroundColor White
    Write-Host '  [1] Fast        - Build (-SkipTests), skip signature & manual, fastest update'
    Write-Host '  [2] Normal      - Release build + targeted tests + standard install (Default)'
    Write-Host '  [3] HighSafety  - Full tests + SHA-256 checksum + strict signature + backup/rollback'
    $pick = Read-Host 'Select mode [1/2/3] (Enter = 2)'
    switch ($pick.Trim()) {
      '1' { $Mode = 'Fast' }
      '3' { $Mode = 'HighSafety' }
      default { $Mode = 'Normal' }
    }
  } else {
    $Mode = 'Normal'
  }
}
Write-Step "Selected mode: $Mode"

# Ensure Windows MSVC Rust toolchain is preferred when building locally.
if (-not $env:RUSTUP_TOOLCHAIN) {
  $env:RUSTUP_TOOLCHAIN = 'stable-x86_64-pc-windows-msvc'
}

# ---- 1. Optional Build Phase (skipped when -NoBuild or custom -SourceExe is given) ------------
$buildScript = Join-Path $PSScriptRoot 'build.ps1'
if (-not $NoBuild -and -not $SourceExe -and (Test-Path $buildScript)) {
  switch ($Mode) {
    'Fast' {
      Write-Step 'Fast build: running .\build.ps1 -SkipTests -NoBump'
      & $buildScript -SkipTests -NoBump
      if ($LASTEXITCODE -ne 0) { Write-Err 'Fast build failed.'; exit $LASTEXITCODE }
    }
    'Normal' {
      Write-Step 'Normal build: running targeted sanity tests (i18n, copy_engine, fluent_layout)'
      & cargo +stable-x86_64-pc-windows-msvc test --profile ci --test test_i18n --test test_copy_engine --test test_fluent_layout
      if ($LASTEXITCODE -ne 0) { Write-Err 'Targeted tests failed.'; exit $LASTEXITCODE }
      Write-Step 'Normal build: packaging release via .\build.ps1 -SkipTests -NoBump'
      & $buildScript -SkipTests -NoBump
      if ($LASTEXITCODE -ne 0) { Write-Err 'Release build failed.'; exit $LASTEXITCODE }
    }
    'HighSafety' {
      Write-Step 'HighSafety build: running full .\build.ps1 -NoBump (release + full test suite + checksums)'
      & $buildScript -NoBump
      if ($LASTEXITCODE -ne 0) { Write-Err 'HighSafety full build/test failed.'; exit $LASTEXITCODE }
    }
  }
}

# ---- 2. Locate and validate the binary --------------------------------------------------------
if (-not $SourceExe) { $SourceExe = Join-Path $PSScriptRoot "dist\$exeName" }
if (-not (Test-Path $SourceExe)) {
  Write-Err "Cannot find '$SourceExe'."
  Write-Host '    Build it first:  .\install.ps1 -Mode Normal  (or .\build.ps1 -SkipTests -NoBump)' -ForegroundColor Yellow
  exit 2
}
Write-Step "Source: $SourceExe"

# HighSafety: verify SHA-256 against dist\checksums.txt when present
if ($Mode -eq 'HighSafety') {
  $checksumFile = Join-Path (Split-Path -Parent $SourceExe) 'checksums.txt'
  if (Test-Path $checksumFile) {
    $actualHash = (Get-FileHash -Path $SourceExe -Algorithm SHA256).Hash.ToLowerInvariant()
    $expectedLine = Select-String -Path $checksumFile -Pattern ([regex]::Escape($exeName)) | Select-Object -First 1
    if ($expectedLine) {
      $expectedHash = ($expectedLine.Line.Trim() -split '\s+')[0].ToLowerInvariant()
      if ($actualHash -ne $expectedHash) {
        Write-Err "SHA-256 mismatch for $exeName! Expected $expectedHash, got $actualHash."
        exit 3
      }
      Write-Ok "SHA-256 verified ($actualHash)."
    } else {
      Write-Warn "checksums.txt found but no entry for $exeName."
    }
  } else {
    Write-Warn "checksums.txt not found alongside $SourceExe."
  }
}

# Signature verification (skipped in Fast mode or when -SkipSignatureCheck is passed)
$shouldVerifySig = (-not $SkipSignatureCheck) -and ($Mode -ne 'Fast')
if ($shouldVerifySig) {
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
      if ($Mode -eq 'HighSafety') {
        Write-Err 'HighSafety mode requires a trusted Authenticode signature (signtool verify /pa failed).'
        Write-Host "    Run '.\install-cert.ps1' first, or explicitly pass -SkipSignatureCheck." -ForegroundColor Yellow
        exit 4
      } else {
        Write-Warn 'The binary is not trusted by signtool on this PC.'
        Write-Warn "Run '.\install-cert.ps1' first, or pass -SkipSignatureCheck to silence this warning."
      }
    } else {
      Write-Ok 'Authenticode signature verified.'
    }
  } elseif ($Mode -eq 'HighSafety') {
    Write-Warn 'signtool.exe not found; skipping Authenticode check (SHA-256 check still active).'
  } else {
    Write-Warn 'signtool.exe not found; skipping signature check.'
  }
}

# ---- 3. Stop running instance, optional backup, copy files ------------------------------------
Get-Process -Name 'SuperCopy', 'supercopy' -ErrorAction SilentlyContinue | ForEach-Object {
  Write-Step "Stopping running $($_.ProcessName) (pid $($_.Id))"
  Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue
  Start-Sleep -Milliseconds 400
}

New-Item -ItemType Directory -Force -Path $installDir | Out-Null

$hadBackup = $false
if ($Mode -eq 'HighSafety' -and (Test-Path $installedExe)) {
  Copy-Item $installedExe $backupExe -Force
  $hadBackup = $true
  Write-Step "Backed up previous binary to $backupExe"
}

Copy-Item $SourceExe $installedExe -Force
Write-Ok "installed to $installedExe"

# HighSafety post-install smoke check with automatic rollback on failure
if ($Mode -eq 'HighSafety') {
  Write-Step 'HighSafety smoke check: running SuperCopy.exe --self-check'
  try {
    & $installedExe --self-check | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Exit code $LASTEXITCODE" }
    Write-Ok 'Post-install --self-check passed.'
    if ($hadBackup -and (Test-Path $backupExe)) { Remove-Item $backupExe -Force -ErrorAction SilentlyContinue }
  } catch {
    Write-Err "Post-install verification failed: $_"
    if ($hadBackup -and (Test-Path $backupExe)) {
      Write-Warn "Rolling back previous binary from $backupExe"
      Copy-Item $backupExe $installedExe -Force
      Remove-Item $backupExe -Force -ErrorAction SilentlyContinue
    }
    exit 5
  }
}

# Ship the user manual next to the binary when not in Fast mode
if ($Mode -ne 'Fast') {
  $manualDir = Join-Path $PSScriptRoot 'docs\manual'
  if (Test-Path $manualDir) {
    $manualTarget = Join-Path $installDir 'manual'
    New-Item -ItemType Directory -Force -Path $manualTarget | Out-Null
    Get-ChildItem $manualDir -Filter '*.pdf' | ForEach-Object {
      Copy-Item $_.FullName (Join-Path $manualTarget $_.Name) -Force
    }
    Write-Ok "manual copied to $manualTarget"
  }
}

# ---- 4. Shortcuts -----------------------------------------------------------------------------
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

# ---- 5. Explorer integration (the app owns the registry work) ---------------------------------
try {
  & $installedExe --install-shell | Out-Null
  Write-Ok 'Explorer context-menu entries registered.'
} catch {
  Write-Warn 'Could not register the Explorer entries; use Options > Install Explorer menu inside the app.'
}

# ---- 6. Uninstall entry ("Apps & features") ---------------------------------------------------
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

# ---- 7. Uninstaller next to the binary --------------------------------------------------------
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
Write-Ok "$appName $version installed for the current user (Mode: $Mode)."
Write-Host "    Run it from the Start Menu, or: $installedExe" -ForegroundColor DarkGray
Write-Host '    Remove it with: .\install.ps1 -Uninstall  (or Apps & features)' -ForegroundColor DarkGray
exit 0
