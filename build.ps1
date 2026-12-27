<#
  build.ps1 - one-click local build for SuperCopy (pure Rust / Win32 / Direct2D)

  Usage:
    .\build.ps1                      # Release build (x64) + tests + package (dist\)
    .\build.ps1 -SkipTests           # Release build (x64, Windows 7 target)
    .\build.ps1 -ModernX64 -NoPackage # Host toolchain for local development
    .\build.ps1 -Arch arm64          # Build Windows ARM64 (aarch64-pc-windows-msvc / gnullvm) -> dist\SuperCopy-arm64.exe
    .\build.ps1 -Arch all -SkipTests # Build both x64 (dist\SuperCopy.exe) and ARM64 (dist\SuperCopy-arm64.exe)
    .\build.ps1 -Sign                # Release build + tests + sign, then VERIFY the signature
    .\build.ps1 -SkipTests -Sign     # Fast build, sign and verify
.\build.ps1 -NoBump -SkipTests # Rebuild the current version and its bundled x64 Explorer extension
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
  [switch]$ShellExtension,
  [switch]$ModernX64,
  [ValidateSet('x64', 'arm64', 'all')]
  [string]$Arch = 'x64'
)

$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $MyInvocation.MyCommand.Path)

# Auto-increment the patch version unless the caller pins an existing release.
if (-not $NoBump) {
  $cargoPath = Join-Path $PSScriptRoot 'Cargo.toml'
  $cargoRaw = Get-Content $cargoPath -Raw -Encoding UTF8
  if ($cargoRaw -match '(?m)^version\s*=\s*"(\d+)\.(\d+)\.(\d+)"') {
    $maj = [int]$Matches[1]; $min = [int]$Matches[2]; $pat = [int]$Matches[3] + 1
    $newVer = "$maj.$min.$pat"
    $packageVersion = [regex]::new('(?m)^version\s*=\s*"\d+\.\d+\.\d+"')
    $cargoUpdated = $packageVersion.Replace($cargoRaw, "version = `"$newVer`"", 1)
    [System.IO.File]::WriteAllText($cargoPath, $cargoUpdated, [System.Text.UTF8Encoding]::new($false))
    $lockPath = Join-Path $PSScriptRoot 'Cargo.lock'
    $lockText = Get-Content -LiteralPath $lockPath -Raw
    foreach ($crateRel in @('crates\supercopy-peer\Cargo.toml', 'crates\supercopy-app\Cargo.toml')) {
      $cratePath = Join-Path $PSScriptRoot $crateRel
      if (Test-Path $cratePath) {
        $crateRaw = Get-Content $cratePath -Raw -Encoding UTF8
        $crateUpdated = $packageVersion.Replace($crateRaw, "version = `"$newVer`"", 1)
        [System.IO.File]::WriteAllText($cratePath, $crateUpdated, [System.Text.UTF8Encoding]::new($false))
      }
    }
    foreach ($pkgName in @('supercopy', 'supercopy-peer', 'supercopy-app')) {
      $lockVersion = [regex]::new("(?m)(^name = `"$pkgName`"\r?\nversion = `")[0-9]+\.[0-9]+\.[0-9]+(`")")
      $lockText = $lockVersion.Replace($lockText, '${1}' + $newVer + '${2}', 1)
    }
    Set-Content -LiteralPath $lockPath -Value $lockText -NoNewline
    Write-Host "== Version bumped to v$newVer ==" -ForegroundColor Magenta
    $issPath = Join-Path $PSScriptRoot 'installer\SuperCopy.iss'
    if (Test-Path $issPath) {
      $issRaw = Get-Content $issPath -Raw -Encoding UTF8
      $innoVersion = [regex]::new('(?m)^([ \t]*#define[ \t]+MyAppVersion[ \t]+)"[^"]+"')
      $issUpdated = $innoVersion.Replace($issRaw, '${1}"' + $newVer + '"', 1)
      [System.IO.File]::WriteAllText($issPath, $issUpdated, [System.Text.UTF8Encoding]::new($false))
    }
  }
}

# Compile output directory: `-BuildDir`, else $env:CARGO_TARGET_DIR, else the conventional `target`.
# Everything cargo writes (objects, intermediate binaries) lands here, while `dist\` holds only what
# is shipped.
$targetDir = if ($BuildDir) { $BuildDir } elseif ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
$env:CARGO_TARGET_DIR = $targetDir
$x64Toolchain = 'nightly-2026-10-13-x86_64-pc-windows-msvc'
$x64Target = 'x86_64-win7-windows-msvc'
$releaseDir = if ($ModernX64) { Join-Path $targetDir 'release' } else {
  Join-Path (Join-Path $targetDir $x64Target) 'release'
}

function Invoke-SuperCopyX64ReleaseBuild {
  param([Parameter(Mandatory)][string[]] $BuildArguments)
  if ($ModernX64) {
    cargo build --locked --release @BuildArguments
  } else {
    cargo "+$x64Toolchain" build -Z build-std=std,panic_unwind --locked --target $x64Target --release @BuildArguments
  }
  if ($LASTEXITCODE -ne 0) { throw "Cargo x64 build failed ($LASTEXITCODE)." }
}

if ($Arch -ne 'arm64' -and -not $ModernX64) {
  $components = rustup component list --toolchain $x64Toolchain --installed
  if ($LASTEXITCODE -ne 0 -or $components -notcontains 'rust-src') {
    rustup toolchain install $x64Toolchain --profile minimal --component rust-src
    if ($LASTEXITCODE -ne 0) { throw 'Failed to install the pinned Win7 compiler and rust-src.' }
  }
}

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
    if ($ShellExtension) { throw 'Use a standard build with -ShellExtension.' }
    Write-Host '== Building Release (x64 No-Activation Edition: supercopy-nokey) ==' -ForegroundColor Cyan
    Invoke-SuperCopyX64ReleaseBuild -BuildArguments @('--features', 'no-activation', '--bin', 'supercopy')
    if (-not $ModernX64) {
      & (Join-Path $PSScriptRoot 'tools/verify-win7-imports.ps1') -Files (Join-Path $releaseDir 'supercopy.exe')
    }
    if ($NoPackage) {
      Write-Host "OK: $(Join-Path $releaseDir 'supercopy.exe')" -ForegroundColor Green
      return
    }
    New-Item -ItemType Directory -Force -Path 'dist' | Out-Null
    Copy-Item (Join-Path $releaseDir 'supercopy.exe') 'dist\SuperCopy-NoKey.exe' -Force
    Write-Host 'OK: dist\SuperCopy-NoKey.exe' -ForegroundColor Green
    exit 0
  }
  Write-Host '== Building Release (x64: supercopy + supercopy-cli + keygen + uninstaller) ==' -ForegroundColor Cyan
  Invoke-SuperCopyX64ReleaseBuild -BuildArguments @('--bin', 'supercopy', '--bin', 'supercopy-cli', '--bin', 'keygen', '--bin', 'uninstaller')
}

$shellDll = $null
if ($ShellExtension -and -not $buildX64) { throw '-ShellExtension currently targets x64 Explorer.' }
if ($buildX64) {
  Invoke-SuperCopyX64ReleaseBuild -BuildArguments @('-p', 'supercopy-shell')
  $shellDll = Join-Path $releaseDir 'supercopy_shell.dll'
  if (-not $ModernX64) {
    & (Join-Path $PSScriptRoot 'tools/verify-win7-imports.ps1') -Files $shellDll
  }
  Write-Host "OK: $shellDll (optional Explorer right-drag menu)" -ForegroundColor Green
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

if ($buildX64 -and -not $ModernX64) {
  $portableBins = @('supercopy.exe', 'supercopy-cli.exe', 'keygen.exe', 'uninstaller.exe') |
    ForEach-Object { Join-Path $releaseDir $_ }
  & (Join-Path $PSScriptRoot 'tools/verify-win7-imports.ps1') -Files $portableBins
}

function Build-SuperCopyInstaller {
  param([string]$App, [string]$Uninstaller, [string]$Shell)
  $previousPayload = $env:SUPERCOPY_BUILD_PAYLOAD
  $previousUninstaller = $env:SUPERCOPY_BUILD_UNINSTALLER
  $previousShell = $env:SUPERCOPY_BUILD_SHELL
  try {
    $env:SUPERCOPY_BUILD_PAYLOAD = (Resolve-Path -LiteralPath $App).Path
    $env:SUPERCOPY_BUILD_UNINSTALLER = (Resolve-Path -LiteralPath $Uninstaller).Path
    $env:SUPERCOPY_BUILD_SHELL = if ($Shell) { (Resolve-Path -LiteralPath $Shell).Path } else { $null }
    Invoke-SuperCopyX64ReleaseBuild -BuildArguments @('--bin', 'setup')
    if (-not $ModernX64) {
      & (Join-Path $PSScriptRoot 'tools/verify-win7-imports.ps1') -Files (Join-Path $releaseDir 'setup.exe')
    }
  } finally {
    $env:SUPERCOPY_BUILD_PAYLOAD = $previousPayload
    $env:SUPERCOPY_BUILD_UNINSTALLER = $previousUninstaller
    $env:SUPERCOPY_BUILD_SHELL = $previousShell
  }
}

if ($NoPackage) {
  if ($buildX64) {
    Build-SuperCopyInstaller -App $exe -Uninstaller (Join-Path $releaseDir 'uninstaller.exe') -Shell $shellDll
    Write-Host "OK: $exe" -ForegroundColor Green
  }
  if ($arm64Exe) { Write-Host "OK: $arm64Exe" -ForegroundColor Green }
  return
}

Write-Host '== Packaging dist\ ==' -ForegroundColor Cyan
New-Item -ItemType Directory -Force -Path dist | Out-Null
if ($shellDll) { Copy-Item $shellDll 'dist\SuperCopyShell.dll' -Force }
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
  Build-SuperCopyInstaller -App 'dist/SuperCopy.exe' -Uninstaller 'dist/SuperCopyUninstall.exe' -Shell 'dist/SuperCopyShell.dll'
  $setupExe = Join-Path $releaseDir 'setup.exe'
  if (Test-Path $setupExe) {
    Copy-Item $setupExe 'dist\SuperCopySetup.exe' -Force
  }
  Write-Host '== Building Unlocked Edition (dist\SuperCopy-Unlocked.exe) ==' -ForegroundColor Cyan
  Invoke-SuperCopyX64ReleaseBuild -BuildArguments @('--features', 'no-activation', '--bin', 'supercopy')
  if (-not $ModernX64) {
    & (Join-Path $PSScriptRoot 'tools/verify-win7-imports.ps1') -Files (Join-Path $releaseDir 'supercopy.exe')
  }
  Copy-Item (Join-Path $releaseDir 'supercopy.exe') 'dist\SuperCopy-Unlocked.exe' -Force
  # Restore standard activation-aware binary in target\release for consistency
  Copy-Item 'dist\SuperCopy.exe' (Join-Path $releaseDir 'supercopy.exe') -Force
}
if ($arm64Exe) {
  Copy-Item $arm64Exe 'dist\SuperCopy-arm64.exe' -Force
}

# A sandboxed/low-integrity workspace labels everything created under it, and executables inherit
# that label — a low-integrity process cannot write %LOCALAPPDATA% or read firewall rules at run
# time. Re-label the deliverables as medium integrity (the default) so `dist\` binaries behave like
# a normal build. This needs ownership of the files, not elevation.
foreach ($name in @('SuperCopy.exe', 'SuperCopy-Unlocked.exe', 'SuperCopyCLI.exe', 'SuperCopySetup.exe', 'SuperCopyUninstall.exe', 'SuperCopy-arm64.exe', 'SuperCopyKeyGen.exe', 'SuperCopyShell.dll')) {
  $distPath = Join-Path 'dist' $name
  if (Test-Path $distPath) {
    & icacls $distPath /setintegritylevel M *> $null
  }
}

function Write-Checksums {
  $lines = @()
  foreach ($name in @('SuperCopy.exe', 'SuperCopy-Unlocked.exe', 'SuperCopyCLI.exe', 'SuperCopySetup.exe', 'SuperCopyUninstall.exe', 'SuperCopy-arm64.exe', 'SuperCopyKeyGen.exe')) {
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
  if ($shellDll) { $payloadFiles += 'dist\SuperCopyShell.dll' }
  & (Join-Path $PSScriptRoot 'sign.ps1') -Files $payloadFiles
  if ($LASTEXITCODE -ne 0) { throw "sign.ps1 failed with exit code $LASTEXITCODE." }

  Write-Host '== Rebuilding installer with the signed payload ==' -ForegroundColor Cyan
  Build-SuperCopyInstaller -App 'dist/SuperCopy.exe' -Uninstaller 'dist/SuperCopyUninstall.exe' -Shell 'dist/SuperCopyShell.dll'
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
