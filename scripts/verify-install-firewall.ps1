<#
  verify-install-firewall.ps1 - end-to-end check of the native installer and the firewall
  diagnostics, without touching the real installation.

  It:
    1. copies the setup out of the workspace (a low-integrity folder label is not preserved by a copy),
    2. silently installs into a scratch folder with no shortcuts,
    3. runs the installed SuperCopy.exe --check-firewall / --self-check and asserts on the output,
    4. uninstalls through the bare SuperCopyUninstall.exe file name (no --uninstall argument),
    5. waits for the uninstaller's self-delete and asserts the folder is gone.

  Usage:
    .\scripts\verify-install-firewall.ps1
    .\scripts\verify-install-firewall.ps1 -Setup dist\SuperCopySetup.exe -Keep
#>
[CmdletBinding()]
param(
  [string]$Setup = (Join-Path (Split-Path -Parent $PSScriptRoot) 'dist\SuperCopySetup.exe'),
  [switch]$Keep
)

$ErrorActionPreference = 'Stop'

$failures = New-Object System.Collections.Generic.List[string]
function Check([string]$name, [bool]$ok, [string]$detail = '') {
  if ($ok) {
    Write-Host ("PASS  {0}" -f $name) -ForegroundColor Green
  } else {
    Write-Host ("FAIL  {0}  {1}" -f $name, $detail) -ForegroundColor Red
    $failures.Add($name)
  }
}

if (-not (Test-Path $Setup)) { throw "setup not found: $Setup" }

$root = Join-Path $env:TEMP ('supercopy-verify-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
$appDir = Join-Path $root 'app'
New-Item -ItemType Directory -Force -Path $root | Out-Null
Write-Host "scratch: $root" -ForegroundColor DarkGray

try {
  # 1. Copy out of the workspace so a low-integrity label cannot follow the executable.
  $setupCopy = Join-Path $root 'SuperCopySetup.exe'
  Copy-Item $Setup $setupCopy -Force

  # 2. Silent install into the scratch directory.
  $installOut = Join-Path $root 'install.txt'
  $p = Start-Process $setupCopy `
    -ArgumentList "--silent --install-dir `"$appDir`" --no-desktop --no-start-menu --no-explorer --no-register" `
    -NoNewWindow -PassThru -RedirectStandardOutput $installOut
  $null = $p.WaitForExit(60000)
  Check 'installer exits 0' ($p.ExitCode -eq 0) "exit=$($p.ExitCode)"
  Check 'SuperCopy.exe installed' (Test-Path (Join-Path $appDir 'SuperCopy.exe'))
  Check 'SuperCopyUninstall.exe installed' (Test-Path (Join-Path $appDir 'SuperCopyUninstall.exe'))
  Get-Content $installOut -ErrorAction SilentlyContinue | Select-Object -Last 2 | ForEach-Object { "      $_" }

  # 3. Installed app diagnostics.
  $exe = Join-Path $appDir 'SuperCopy.exe'
  if (Test-Path $exe) {
    $fwOut = Join-Path $root 'firewall.txt'
    $p = Start-Process $exe -ArgumentList '--check-firewall' -NoNewWindow -PassThru -RedirectStandardOutput $fwOut
    $null = $p.WaitForExit(60000)
    $fw = Get-Content $fwOut -Raw -ErrorAction SilentlyContinue
    Check 'check-firewall exits 0' ($p.ExitCode -eq 0) "exit=$($p.ExitCode)"
    Check 'check-firewall reports an integrity level' ($fw -match 'integrity: (low|medium|high|system)')
    Check 'check-firewall reports a verdict' ($fw -match 'verdict: (allow|block)')
    Check 'installed copy is not low integrity' ($fw -notmatch 'integrity: low')

    $settingsPath = Join-Path $env:APPDATA 'SuperCopy\settings.json'
    if (Test-Path $settingsPath) {
      $port = (Get-Content $settingsPath -Raw | ConvertFrom-Json).lanTcpPort
      if ($port) {
        Check "check-firewall uses configured port $port" ($fw -match "port=$port")
      }
    }
    ($fw -split "`r?`n") | Where-Object { $_ -match 'integrity:|verdict:|allowed:' } |
      ForEach-Object { "      $($_.Trim())" }

    $scOut = Join-Path $root 'selfcheck.txt'
    $p = Start-Process $exe -ArgumentList '--self-check' -NoNewWindow -PassThru -RedirectStandardOutput $scOut
    $null = $p.WaitForExit(60000)
    $sc = Get-Content $scOut -Raw -ErrorAction SilentlyContinue
    Check 'self-check exits 0' ($p.ExitCode -eq 0) "exit=$($p.ExitCode)"
    Check 'self-check includes install_dir' ($sc -match 'install_dir:')
    Check 'self-check includes firewall section' ($sc -match 'firewall:')
  }

  # 4. Uninstall through the bare uninstaller file name (the double-click path).
  $uni = Join-Path $appDir 'SuperCopyUninstall.exe'
  if (Test-Path $uni) {
    $uniOut = Join-Path $root 'uninstall.txt'
    $p = Start-Process $uni -ArgumentList '--silent' -NoNewWindow -PassThru -RedirectStandardOutput $uniOut
    $null = $p.WaitForExit(60000)
    Check 'uninstaller exits 0 without --uninstall' ($p.ExitCode -eq 0) "exit=$($p.ExitCode)"

    # The uninstaller schedules its own deletion; poll for it rather than sleeping a fixed time.
    $deadline = (Get-Date).AddSeconds(25)
    while ((Test-Path $appDir) -and ((Get-Date) -lt $deadline)) { Start-Sleep -Milliseconds 500 }
    Check 'install folder removed' (-not (Test-Path $appDir))
  }
}
finally {
  if (-not $Keep) {
    Remove-Item $root -Recurse -Force -ErrorAction SilentlyContinue
  } else {
    Write-Host "kept: $root" -ForegroundColor DarkGray
  }
}

if ($failures.Count -gt 0) {
  Write-Host ("`n{0} check(s) failed." -f $failures.Count) -ForegroundColor Red
  exit 1
}
Write-Host "`nALL CHECKS PASSED" -ForegroundColor Green
exit 0
