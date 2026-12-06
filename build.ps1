<#
  build.ps1 - one-click local build for SuperCopy (pure Rust / Win32 / Direct2D)

  Usage:
    .\build.ps1                      # Release build (x64) + tests + package (dist\)
    .\build.ps1 -SkipTests           # Release build (x64) only
    .\build.ps1 -Arch arm64          # Build Windows ARM64 (aarch64-pc-windows-msvc / gnullvm) -> dist\SuperCopy-arm64.exe
    .\build.ps1 -Arch all -SkipTests # Build both x64 (dist\SuperCopy.exe) and ARM64 (dist\SuperCopy-arm64.exe)
    .\build.ps1 -Sign                # Release build + tests + sign, then VERIFY the signature
    .\build.ps1 -SkipTests -Sign     # Fast build, sign and verify
    .\build.ps1 -BuildDir out        # Put ALL compile output in .\out instead of .\target

  Why -BuildDir exists: `cargo clean` (and clean.ps1) wipes `target\`, which also wipes the packaged
  binaries in `dist\` if you keep them there. Setting a separate compile directory keeps the
  intermediate objects away from the deliverables.
#>
[CmdletBinding()]
param(
  [switch]$SkipTests,
  [switch]$Sign,
  [switch]$NoBump,
  [switch]$NoActivation,
  [string]$BuildDir,
  [switch]$NoPackage,
  [ValidateSet('x64', 'arm64', 'all')]
  [string]$Arch = 'x64'
)

$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $MyInvocation.MyCommand.Path)

# Auto-increment patch version in Cargo.toml & installer/SuperCopy.iss on every build (unless -NoBump)
if (-not $NoBump) {
  $cargoPath = Join-Path $PSScriptRoot 'Cargo.toml'
  $cargoRaw = Get-Content $cargoPath -Raw -Encoding UTF8
  if ($cargoRaw -match '(?m)^version\s*=\s*"(\d+)\.(\d+)\.(\d+)"') {
    $maj = [int]$Matches[1]; $min = [int]$Matches[2]; $pat = [int]$Matches[3] + 1
    $newVer = "$maj.$min.$pat"
    $cargoUpdated = [regex]::Replace($cargoRaw, '(?m)^version\s*=\s*"\d+\.\d+\.\d+"', "version = `"$newVer`"", 1)
    [System.IO.File]::WriteAllText($cargoPath, $cargoUpdated, [System.Text.UTF8Encoding]::new($false))
    Write-Host "== Version bumped to v$newVer ==" -ForegroundColor Magenta
    $issPath = Join-Path $PSScriptRoot 'installer\SuperCopy.iss'
    if (Test-Path $issPath) {
      $issRaw = Get-Content $issPath -Raw -Encoding UTF8
      $issUpdated = [regex]::Replace($issRaw, '(?m)^#define\s+MyAppVersion\s+"[^"]+"', "#define MyAppVersion `"$newVer`"", 1)
      [System.IO.File]::WriteAllText($issPath, $issUpdated, [System.Text.UTF8Encoding]::new($false))
    }
  }
}

# Compile output directory: `-BuildDir`, else $env:CARGO_TARGET_DIR, else the conventional `target`.
# Everything cargo writes (objects, intermediate binaries) lands here, while `dist\` holds only what
# is shipped.
$targetDir = if ($BuildDir) { $BuildDir } elseif ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
$env:CARGO_TARGET_DIR = $targetDir
$releaseDir = Join-Path $targetDir 'release'
Write-Host "== Build directory: $targetDir ==" -ForegroundColor DarkGray

if (-not (Test-Path (Join-Path $targetDir '.'))) {
  New-Item -ItemType Directory -Force -Path $targetDir | Out-Null
}

if (-not $SkipTests) {
  Write-Host '== Running tests ==' -ForegroundColor Cyan
  cargo test --release
  if ($LASTEXITCODE -ne 0) { throw 'Tests failed.' }
}

$buildX64 = ($Arch -eq 'x64' -or $Arch -eq 'all')
$buildArm64 = ($Arch -eq 'arm64' -or $Arch -eq 'all')

if ($buildX64) {
  if ($NoActivation) {
    Write-Host '== Building Release (x64 No-Activation Edition: supercopy-nokey) ==' -ForegroundColor Cyan
    cargo build --release --features no-activation --bin supercopy
    if ($LASTEXITCODE -ne 0) { throw 'Cargo x64 no-activation build failed.' }
    New-Item -ItemType Directory -Force -Path 'dist' | Out-Null
    Copy-Item (Join-Path $releaseDir 'supercopy.exe') 'dist\SuperCopy-NoKey.exe' -Force
    Write-Host 'OK: dist\SuperCopy-NoKey.exe' -ForegroundColor Green
    exit 0
  }
  Write-Host '== Building Release (x64: supercopy + supercopy-cli + keygen + uninstaller) ==' -ForegroundColor Cyan
  cargo build --release --bin supercopy --bin supercopy-cli --bin keygen --bin uninstaller
  if ($LASTEXITCODE -ne 0) { throw 'Cargo x64 build failed.' }
}

$arm64Exe = $null
if ($buildArm64) {
  $hostTriple = (rustc -vV | Select-String '^host:\s*(.+)$').Matches.Groups[1].Value.Trim()
  $arm64Target = if ($hostTriple -like '*-gnu*') { 'aarch64-pc-windows-gnullvm' } else { 'aarch64-pc-windows-msvc' }
  $installedTargets = (rustup target list --installed) -join "`n"
  if ($installedTargets -notmatch [regex]::Escape($arm64Target)) {
    Write-Host "== Installing Rust ARM64 target ($arm64Target) ==" -ForegroundColor Cyan
    rustup target add $arm64Target
    if ($LASTEXITCODE -ne 0) { throw "Failed to install Rust target $arm64Target." }
  }
  Write-Host "== Building Release (ARM64: $arm64Target) ==" -ForegroundColor Cyan
  cargo build --release --target $arm64Target
  if ($LASTEXITCODE -ne 0) { throw "Cargo ARM64 ($arm64Target) build failed." }
  $arm64Exe = Join-Path (Join-Path (Join-Path $targetDir $arm64Target) 'release') 'supercopy.exe'
  if (-not (Test-Path $arm64Exe)) { throw "cargo finished but '$arm64Exe' is missing." }
}

$exe = Join-Path $releaseDir 'supercopy.exe'
if ($buildX64 -and -not (Test-Path $exe)) { throw "cargo finished but '$exe' is missing." }

if ($NoPackage) {
  if ($buildX64) { Write-Host "OK: $exe" -ForegroundColor Green }
  if ($arm64Exe) { Write-Host "OK: $arm64Exe" -ForegroundColor Green }
  return
}

Write-Host '== Packaging dist\ ==' -ForegroundColor Cyan
New-Item -ItemType Directory -Force -Path dist | Out-Null
if ($buildX64) {
  Copy-Item $exe 'dist\SuperCopy.exe' -Force
  $cliExe = Join-Path $releaseDir 'supercopy-cli.exe'
  if (Test-Path $cliExe) {
    Copy-Item $cliExe 'dist\SuperCopyCLI.exe' -Force
  }
  $keygen = Join-Path $releaseDir 'keygen.exe'
  if (Test-Path $keygen) {
    Copy-Item $keygen 'dist\SuperCopyKeyGen.exe' -Force
  }
  # The installer embeds this small uninstaller, so it must exist before `setup` is built.
  $uninstaller = Join-Path $releaseDir 'uninstaller.exe'
  if (Test-Path $uninstaller) {
    Copy-Item $uninstaller 'dist\SuperCopyUninstall.exe' -Force
  } else {
    throw "cargo finished but '$uninstaller' is missing."
  }
  Write-Host '== Building Native Windows Installer (dist\SuperCopySetup.exe) ==' -ForegroundColor Cyan
  cargo build --release --bin setup
  if ($LASTEXITCODE -ne 0) { throw 'Cargo setup installer build failed.' }
  $setupExe = Join-Path $releaseDir 'setup.exe'
  if (Test-Path $setupExe) {
    Copy-Item $setupExe 'dist\SuperCopySetup.exe' -Force
  }
}
if ($arm64Exe) {
  Copy-Item $arm64Exe 'dist\SuperCopy-arm64.exe' -Force
}

# A sandboxed/low-integrity workspace labels everything created under it, and executables inherit
# that label — a low-integrity process cannot write %LOCALAPPDATA% or read firewall rules at run
# time. Re-label the deliverables as medium integrity (the default) so `dist\` binaries behave like
# a normal build. This needs ownership of the files, not elevation.
foreach ($name in @('SuperCopy.exe', 'SuperCopyCLI.exe', 'SuperCopySetup.exe', 'SuperCopyUninstall.exe', 'SuperCopy-arm64.exe', 'SuperCopyKeyGen.exe')) {
  $distPath = Join-Path 'dist' $name
  if (Test-Path $distPath) {
    & icacls $distPath /setintegritylevel M *> $null
  }
}

function Write-Checksums {
  $lines = @()
  foreach ($name in @('SuperCopy.exe', 'SuperCopyCLI.exe', 'SuperCopySetup.exe', 'SuperCopyUninstall.exe', 'SuperCopy-arm64.exe', 'SuperCopyKeyGen.exe')) {
    $path = Join-Path 'dist' $name
    if (Test-Path $path) {
      $hash = (Get-FileHash $path -Algorithm SHA256).Hash.ToLower()
      $lines += "$hash  $name"
    }
  }
  if ($lines.Count -gt 0) { $lines -join "`n" | Set-Content 'dist\checksums.txt' }
}
Write-Checksums

if (Test-Path 'dist\SuperCopy.exe') {
  $len = (Get-Item 'dist\SuperCopy.exe').Length
  $mb = [math]::Round($len / 1MB, 2)
  $kb = [math]::Round($len / 1KB, 1)
  Write-Host "OK: dist\SuperCopy.exe ($len bytes / $kb KB / $mb MB)" -ForegroundColor Green
}
if (Test-Path 'dist\SuperCopyCLI.exe') {
  $clen = (Get-Item 'dist\SuperCopyCLI.exe').Length
  $cmb = [math]::Round($clen / 1MB, 2)
  Write-Host "OK: dist\SuperCopyCLI.exe ($clen bytes / $cmb MB)" -ForegroundColor Green
}
if (Test-Path 'dist\SuperCopySetup.exe') {
  $slen = (Get-Item 'dist\SuperCopySetup.exe').Length
  $smb = [math]::Round($slen / 1MB, 2)
  Write-Host "OK: dist\SuperCopySetup.exe ($slen bytes / $smb MB)" -ForegroundColor Green
}
if (Test-Path 'dist\SuperCopy-arm64.exe') {
  $alen = (Get-Item 'dist\SuperCopy-arm64.exe').Length
  $amb = [math]::Round($alen / 1MB, 2)
  $akb = [math]::Round($alen / 1KB, 1)
  Write-Host "OK: dist\SuperCopy-arm64.exe ($alen bytes / $akb KB / $amb MB)" -ForegroundColor Green
}
if (Test-Path 'dist\SuperCopyKeyGen.exe') {
  $klen = (Get-Item 'dist\SuperCopyKeyGen.exe').Length
  Write-Host "OK: dist\SuperCopyKeyGen.exe ($klen bytes / $([math]::Round($klen / 1MB, 2)) MB)" -ForegroundColor Green
}
Write-Host 'Checksums written to dist\checksums.txt' -ForegroundColor Green

if ($Sign) {
  # Sign the payload BEFORE the installer embeds it: otherwise the installed SuperCopy.exe is an
  # unsigned copy of a signed file, which is how "the installed exe is unsigned" reports happen.
  Write-Host '== Signing payload binaries (before packaging the installer) ==' -ForegroundColor Cyan
  $payloadFiles = @('dist\SuperCopy.exe', 'dist\SuperCopyUninstall.exe', 'dist\SuperCopyKeyGen.exe')
  if (Test-Path 'dist\SuperCopy-arm64.exe') { $payloadFiles += 'dist\SuperCopy-arm64.exe' }
  & (Join-Path $PSScriptRoot 'sign.ps1') -Files $payloadFiles
  if ($LASTEXITCODE -ne 0) { throw "sign.ps1 failed with exit code $LASTEXITCODE." }

  Write-Host '== Rebuilding installer with the signed payload ==' -ForegroundColor Cyan
  cargo build --release --bin setup
  if ($LASTEXITCODE -ne 0) { throw 'Cargo setup rebuild failed.' }
  $setupExe = Join-Path $releaseDir 'setup.exe'
  if (-not (Test-Path $setupExe)) { throw "cargo finished but '$setupExe' is missing." }
  Copy-Item $setupExe 'dist\SuperCopySetup.exe' -Force

  Write-Host '== Signing the installer ==' -ForegroundColor Cyan
  & (Join-Path $PSScriptRoot 'sign.ps1') -Files @('dist\SuperCopySetup.exe')
  if ($LASTEXITCODE -ne 0) { throw "sign.ps1 failed with exit code $LASTEXITCODE." }

  Write-Checksums
  Write-Host 'Updated signed checksums in dist\checksums.txt' -ForegroundColor Green

  # Signing without verifying is how "the exe is unsigned" reports happen: prove it here.
  Write-Host '== Verifying signature ==' -ForegroundColor Cyan
  & (Join-Path $PSScriptRoot 'install-cert.ps1') -VerifyOnly
  if ($LASTEXITCODE -ne 0) {
    Write-Host 'Signature verification FAILED.' -ForegroundColor Red
    Write-Host 'If the error is "certificate chain ... not trusted", run:' -ForegroundColor Yellow
    Write-Host '    .\install-cert.ps1            # trust the certificate for this user' -ForegroundColor Yellow
    throw 'Signed binaries did not verify.'
  }
  Write-Host 'Signature verified: the binaries are signed and the certificate is trusted.' -ForegroundColor Green
}
