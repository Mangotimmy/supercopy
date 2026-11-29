<#
  sign.ps1 - Automated Code Signing for SuperCopy via Windows signtool.exe
  Reference: https://ooorito.com/code-singing-with-signtool/

  Usage:
    .\sign.ps1                                   # Sign dist\SuperCopy.exe using auto-generated/existing cert
    .\sign.ps1 -PfxPath "mycert.pfx" -Password "pass"
    .\sign.ps1 -Files @("dist\SuperCopy.exe")
#>
[CmdletBinding()]
param(
  [string]$PfxPath,
  [string]$Password = "SuperCopyCodeSign123!",
  [string]$CertSubject = "CN=SuperCopy Open Source",
  [string]$TimestampServer = "http://timestamp.digicert.com",
  [string[]]$Files = @("dist\SuperCopy.exe", "dist\SuperCopySetup.exe", "dist\SuperCopyUninstall.exe", "dist\SuperCopyKeyGen.exe"),
  [switch]$InstallCert
)

$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $MyInvocation.MyCommand.Path)

Write-Host "=================================================" -ForegroundColor Cyan
Write-Host " SuperCopy Authenticode Code Signing Pipeline " -ForegroundColor Cyan
Write-Host "=================================================" -ForegroundColor Cyan

# 1. Locate signtool.exe
$candidatePaths = @(
  "C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\signtool.exe",
  "C:\Program Files (x86)\Windows Kits\10\bin\*\x64\signtool.exe",
  "C:\Program Files (x86)\Windows Kits\10\App Certification Kit\signtool.exe",
  "C:\Program Files\Microsoft Visual Studio\*\*\bin\Hostx64\x64\signtool.exe"
)

$signtool = $null
foreach ($pattern in $candidatePaths) {
  $matched = Get-Item $pattern -ErrorAction SilentlyContinue | Select-Object -First 1
  if ($matched -and (Test-Path $matched.FullName)) {
    $signtool = $matched.FullName
    break
  }
}

if (-not $signtool) {
  $fromPath = Get-Command signtool.exe -ErrorAction SilentlyContinue
  if ($fromPath) {
    $signtool = $fromPath.Source
  }
}

if (-not $signtool) {
  throw "Could not locate signtool.exe. Please install Windows 10/11 SDK or Visual Studio."
}

Write-Host "[+] Using SignTool: $signtool" -ForegroundColor Green

# 2. Resolve or generate Code Signing Certificate
$resolvedPfx = $null
$defaultPfx = Join-Path $PSScriptRoot "SuperCopy.pfx"

if ($PfxPath -and (Test-Path $PfxPath)) {
  $resolvedPfx = (Resolve-Path $PfxPath).Path
  Write-Host "[+] Using provided PFX: $resolvedPfx" -ForegroundColor Green
} elseif (Test-Path $defaultPfx) {
  $resolvedPfx = $defaultPfx
  Write-Host "[+] Using existing repo PFX: $resolvedPfx" -ForegroundColor Green
} else {
  Write-Host "[*] Searching for existing Code Signing Cert in CurrentUser\My..." -ForegroundColor Yellow
  $existingCert = Get-ChildItem Cert:\CurrentUser\My | Where-Object {
    $_.Subject -like "*$CertSubject*" -and $_.HasPrivateKey
  } | Select-Object -First 1

  if (-not $existingCert) {
    Write-Host "[*] Creating new self-signed Code Signing Certificate: $CertSubject" -ForegroundColor Yellow
    $existingCert = New-SelfSignedCertificate `
      -Type CodeSigningCert `
      -Subject $CertSubject `
      -CertStoreLocation Cert:\CurrentUser\My `
      -NotAfter (Get-Date).AddYears(5)
    $InstallCert = $true
  }

  $securePass = ConvertTo-SecureString -String $Password -Force -AsPlainText
  Export-PfxCertificate -Cert $existingCert -FilePath $defaultPfx -Password $securePass | Out-Null
  $resolvedPfx = $defaultPfx
  Write-Host "[+] Exported Code Signing PFX to: $resolvedPfx" -ForegroundColor Green
}

# Trust in CurrentUser\TrustedPublisher non-interactively (without touching Root to avoid interactive dialog)
try {
  $securePass = ConvertTo-SecureString -String $Password -Force -AsPlainText
  Import-PfxCertificate -FilePath $resolvedPfx -CertStoreLocation Cert:\CurrentUser\TrustedPublisher -Password $securePass -ErrorAction SilentlyContinue | Out-Null
} catch {}

# 3. Sign target files
# A missing file used to be "skipped" quietly and the script still printed a green
# "Signing Complete: 0 binary(ies) signed" — which is exactly how a build ends up shipping an
# unsigned exe while the log looks successful. Missing inputs are now a hard error.
$missing = @($Files | Where-Object { -not (Test-Path $_) })
if ($missing.Count -gt 0) {
  Write-Host "[!] These requested files do not exist:" -ForegroundColor Red
  $missing | ForEach-Object { Write-Host "      $_" -ForegroundColor Red }
  Write-Host "    Build first:  .\build.ps1 -SkipTests   (or remove clean.ps1 output assumptions)" -ForegroundColor Yellow
  exit 3
}

$signedCount = 0
$unverified = @()
foreach ($file in $Files) {
  if (Test-Path $file) {
    Write-Host "`n[*] Signing '$file' with SHA256 digest..." -ForegroundColor Cyan

    $signed = $false
    # Try RFC 3161 timestamping first
    if ($TimestampServer) {
      try {
        & $signtool sign /fd SHA256 /f $resolvedPfx /p $Password /tr $TimestampServer /td SHA256 $file
        if ($LASTEXITCODE -eq 0) {
          $signed = $true
          Write-Host "[+] Successfully signed with timestamp from $TimestampServer" -ForegroundColor Green
        }
      } catch {
        Write-Warning "Timestamping failed or timed out. Falling back to signature without timestamp."
      }
    }

    # Fallback to local signature without timestamp if offline
    if (-not $signed) {
      & $signtool sign /fd SHA256 /f $resolvedPfx /p $Password $file
      if ($LASTEXITCODE -ne 0) {
        throw "SignTool failed to sign '$file' (Exit Code: $LASTEXITCODE)."
      }
      Write-Host "[+] Successfully signed (offline / no timestamp)." -ForegroundColor Green
      $signed = $true
    }

    if ($signed) {
      $signedCount++
    }

    # Verify the signature we just applied.
    Write-Host "[*] Verifying Authenticode signature of '$file'..." -ForegroundColor Cyan
    & $signtool verify /pa /v $file | Out-Null
    if ($LASTEXITCODE -eq 0) {
      Write-Host "[OK] Signature verified successfully for '$file'!" -ForegroundColor Green
    } else {
      $unverified += $file
      Write-Host "[X] '$file' is signed but does NOT verify on this machine." -ForegroundColor Red
      Write-Host "    The self-signed certificate is not trusted here. Fix it with:" -ForegroundColor Yellow
      Write-Host "        .\install-cert.ps1" -ForegroundColor Yellow
    }
  } else {
    Write-Host "[-] Skipping missing target file: $file" -ForegroundColor DarkGray
  }
}

Write-Host "`n=================================================" -ForegroundColor Green
Write-Host " Signing Complete: $signedCount binary(ies) signed." -ForegroundColor Green
Write-Host "=================================================" -ForegroundColor Green

if ($signedCount -eq 0) {
  Write-Host "[X] Nothing was signed." -ForegroundColor Red
  exit 4
}
if ($unverified.Count -gt 0) {
  Write-Host "[X] $($unverified.Count) signed file(s) failed verification." -ForegroundColor Red
  exit 5
}
exit 0
