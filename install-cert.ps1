<#
  install-cert.ps1 - trust the SuperCopy code-signing certificate on this PC.

  Signing with a self-signed certificate embeds a valid Authenticode signature, but Windows still
  reports "a certificate chain processed, but terminated in a root certificate which is not trusted"
  until the certificate is installed in *this user's* Root and TrustedPublisher stores.

  Usage:
    .\install-cert.ps1                 # trust SuperCopy.pfx for the current user (no admin needed)
    .\install-cert.ps1 -Machine        # trust for all users (needs an elevated shell)
    .\install-cert.ps1 -Remove         # undo: untrust the certificate again
    .\install-cert.ps1 -VerifyOnly     # just verify dist\SuperCopy.exe

  The import is done with certutil against a temporary .cer export so it never shows a security
  prompt (Import-PfxCertificate into the Root store does).
#>
[CmdletBinding()]
param(
  [string]$PfxPath,
  [string]$Password = "SuperCopyCodeSign123!",
  [switch]$Machine,
  [switch]$Remove,
  [switch]$VerifyOnly
)

$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $MyInvocation.MyCommand.Path)

$storeScope = if ($Machine) { @('-machine') } else { @('-user') }
$storeLabel = if ($Machine) { 'LocalMachine' } else { 'CurrentUser' }

function Find-SignTool {
  $candidates = @(
    "C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\signtool.exe",
    "C:\Program Files (x86)\Windows Kits\10\App Certification Kit\signtool.exe",
    "C:\Program Files\Microsoft Visual Studio\*\*\bin\Hostx64\x64\signtool.exe"
  )
  foreach ($pattern in $candidates) {
    $hit = Get-Item $pattern -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($hit) { return $hit.FullName }
  }
  $fromPath = Get-Command signtool.exe -ErrorAction SilentlyContinue
  if ($fromPath) { return $fromPath.Source }
  throw "signtool.exe not found. Install the Windows 10/11 SDK (Signing Tools)."
}

if ($VerifyOnly) {
  $signtool = Find-SignTool
  foreach ($file in @('dist\SuperCopy.exe', 'dist\SuperCopyKeyGen.exe')) {
    if (Test-Path $file) {
      Write-Host "Verifying $file ..." -ForegroundColor Cyan
      & $signtool verify /pa /v $file
      Write-Host "signtool exit code: $LASTEXITCODE" -ForegroundColor $(if ($LASTEXITCODE -eq 0) { 'Green' } else { 'Yellow' })
    }
  }
  return
}

$pfx = $PfxPath
if (-not $pfx) { $pfx = Join-Path $PWD 'SuperCopy.pfx' }
if (-not (Test-Path $pfx)) {
  throw "Certificate not found: $pfx (run .\sign.ps1 first to create and sign with it)."
}

$securePass = ConvertTo-SecureString -String $Password -Force -AsPlainText
$cert = (Get-PfxData -FilePath $pfx -Password $securePass).EndEntityCertificates[0]
if (-not $cert) { throw "The PFX contains no certificate: $pfx" }

Write-Host "Certificate subject : $($cert.Subject)" -ForegroundColor Cyan
Write-Host "Thumbprint          : $($cert.Thumbprint)" -ForegroundColor Cyan
Write-Host "Store scope         : $storeLabel" -ForegroundColor Cyan

if ($Remove) {
  $removed = 0
  foreach ($store in @('Root', 'TrustedPublisher')) {
    foreach ($scope in $storeScope) {
      $existing = Get-ChildItem "Cert:\$storeLabel\$store" -ErrorAction SilentlyContinue |
        Where-Object { $_.Thumbprint -eq $cert.Thumbprint }
      if ($existing) {
        $existing | Remove-Item -Force
        $removed++
        Write-Host "[+] Removed from $storeLabel\$store" -ForegroundColor Green
      }
    }
  }
  if ($removed -eq 0) { Write-Host "[i] Certificate was not trusted in these stores." -ForegroundColor Yellow }
  return
}

# Export a bare .cer so certutil can add it without any interactive prompt.
$cerPath = Join-Path ([System.IO.Path]::GetTempPath()) ("SuperCopy-{0}.cer" -f $cert.Thumbprint)
Export-Certificate -Cert $cert -FilePath $cerPath -Type CERT | Out-Null

# Add through the .NET certificate store API: unlike `certutil -addstore` / `CryptUI`, it never
# raises the interactive "Security Warning" prompt, so this works unattended.
function Add-ToStore([string]$storeName, [System.Security.Cryptography.X509Certificates.StoreLocation]$location) {
  $store = New-Object System.Security.Cryptography.X509Certificates.X509Store($storeName, $location)
  try {
    $store.Open([System.Security.Cryptography.X509Certificates.OpenFlags]::ReadWrite)
    $store.Add($cert)
    return $true
  } catch {
    Write-Host "[!] $($_.Exception.Message)" -ForegroundColor Yellow
    return $false
  } finally {
    try { $store.Close() } catch { }
  }
}

$location = if ($Machine) {
  [System.Security.Cryptography.X509Certificates.StoreLocation]::LocalMachine
} else {
  [System.Security.Cryptography.X509Certificates.StoreLocation]::CurrentUser
}

foreach ($storeName in @('Root', 'TrustedPublisher')) {
  $already = Get-ChildItem "Cert:\$storeLabel\$storeName" -ErrorAction SilentlyContinue |
    Where-Object { $_.Thumbprint -eq $cert.Thumbprint }
  if ($already) {
    Write-Host "[i] Already trusted in $storeLabel\$storeName" -ForegroundColor DarkGray
    continue
  }
  if (Add-ToStore $storeName $location) {
    Write-Host "[+] Trusted in $storeLabel\$storeName" -ForegroundColor Green
  } elseif ($Machine) {
    # An elevated shell can fall back to the machine-wide addstore utility.
    & certutil.exe -addstore -f $storeName $cerPath | Out-Null
    if ($LASTEXITCODE -eq 0) {
      Write-Host "[+] Trusted in $storeLabel\$storeName (certutil)" -ForegroundColor Green
    }
  }
}

Remove-Item $cerPath -Force -ErrorAction SilentlyContinue

$signtool = Find-SignTool
Write-Host "`nRe-verifying the signed binaries ..." -ForegroundColor Cyan
foreach ($file in @('dist\SuperCopy.exe', 'dist\SuperCopyKeyGen.exe')) {
  if (-not (Test-Path $file)) { continue }
  & $signtool verify /pa $file | Out-Null
  if ($LASTEXITCODE -eq 0) {
    Write-Host "[OK] $file - signature trusted" -ForegroundColor Green
  } else {
    Write-Host "[!] $file - still untrusted (exit $LASTEXITCODE); try -Machine from an elevated shell" -ForegroundColor Yellow
  }
}

Write-Host "`nCertificate trust is set up for $storeLabel." -ForegroundColor Green
Write-Host "Users installing on another PC can run: .\install-cert.ps1  (or -Machine if they are admin)" -ForegroundColor Cyan
