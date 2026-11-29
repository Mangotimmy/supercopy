$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$exe = Join-Path $root 'build\Release\SuperCopy.exe'
if (-not (Test-Path $exe)) { throw "SuperCopy.exe not found: $exe" }
$outDir = Join-Path $env:TEMP 'scui_settings_pmv2'
New-Item -ItemType Directory -Force -Path $outDir | Out-Null
$probeSource = Join-Path $PSScriptRoot 'probe_settings_native.cpp'
$probeExe = Join-Path $env:TEMP 'probe_settings_native.exe'

$vswhere = Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Microsoft Visual Studio\Installer\vswhere.exe'
$vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vs) { throw 'Visual Studio C++ tools not found' }
$vcvars = Join-Path $vs 'VC\Auxiliary\Build\vcvars64.bat'
$compile = 'call "' + $vcvars + '" >nul && cl /nologo /EHsc /std:c++17 /W4 /DUNICODE /D_UNICODE /DNOMINMAX /D_WIN32_WINNT=0x0601 /DWINVER=0x0601 /DWIN32_LEAN_AND_MEAN /I "' + $root + '\src" /I "' + $root + '\src\ui" "' + $probeSource + '" /link /SUBSYSTEM:CONSOLE /MANIFEST:EMBED /MANIFESTINPUT:"' + $root + '\src\app.manifest" user32.lib gdi32.lib comctl32.lib shell32.lib ole32.lib advapi32.lib /out:"' + $probeExe + '"'
$compileOutput = cmd /c $compile 2>&1
if ($LASTEXITCODE -ne 0) { Write-Output $compileOutput; throw 'native settings probe compile failed' }

$probeOutput = & $probeExe $exe $outDir 2>&1
$probeOutput | ForEach-Object { Write-Output $_ }
$probeExit = $LASTEXITCODE

$evidenceDir = Join-Path $root 'docs\ui-redesign\evidence'
New-Item -ItemType Directory -Force -Path $evidenceDir | Out-Null
$measurements = Join-Path $evidenceDir 'settings_pmv2_measurements.txt'
$header = @(
  'SuperCopy Settings PMv2 native probe (t10/DR-1)',
  ('date: ' + (Get-Date).ToString('o')),
  ('host monitor DPI: reported by probe below'),
  ('output directory: ' + $outDir),
  ''
)
Set-Content -Path $measurements -Value ($header + $probeOutput) -Encoding UTF8

Add-Type -AssemblyName System.Drawing
$screenshots = Join-Path $root 'docs\ui-redesign\screenshots'
New-Item -ItemType Directory -Force -Path $screenshots | Out-Null
$mapping = @(
  @{ Source = 'settings_pmv2_760x560_page0.bmp'; Target = 'settings_200pct_760x560_page0.png' },
  @{ Source = 'settings_pmv2_760x560_page0.bmp'; Target = 'a14_settings_200pct_760x560.png' },
  @{ Source = 'settings_min_640x420_page5.bmp'; Target = 'settings_min_640x420_page5.png' },
  @{ Source = 'settings_648x420_page5.bmp'; Target = 'a15_settings_real_648x420.png' },
  @{ Source = 'settings_820x600_page5.bmp'; Target = 'a16_settings_real_resize_820x600.png' }
)
foreach ($item in $mapping) {
  $source = Join-Path $outDir $item.Source
  if (-not (Test-Path $source)) { throw "missing capture: $source" }
  $bitmap = [System.Drawing.Bitmap]::FromFile($source)
  $target = Join-Path $screenshots $item.Target
  $bitmap.Save($target, [System.Drawing.Imaging.ImageFormat]::Png)
  Write-Output ('captured ' + $target + ' (' + $bitmap.Width + 'x' + $bitmap.Height + ')')
  $bitmap.Dispose()
}

# Explicit 96-DPI harness measurement (no 96-DPI display is available on this host).
$settingsHarnessSource = Join-Path $PSScriptRoot 'harness_settings.cpp'
$settingsHarnessExe = Join-Path $env:TEMP 'harness_settings_t10.exe'
$harnessCompile = 'call "' + $vcvars + '" >nul && cl /nologo /EHsc /std:c++17 /W4 /DUNICODE /D_UNICODE /DNOMINMAX /D_WIN32_WINNT=0x0601 /DWINVER=0x0601 /DWIN32_LEAN_AND_MEAN /I "' + $root + '\src" /I "' + $root + '\src\ui" "' + $settingsHarnessSource + '" "' + $root + '\build\Release\supercopy_core.lib" /link /SUBSYSTEM:CONSOLE /MANIFEST:EMBED /MANIFESTINPUT:"' + $root + '\src\app.manifest" user32.lib gdi32.lib comctl32.lib shell32.lib ole32.lib advapi32.lib shlwapi.lib bcrypt.lib /out:"' + $settingsHarnessExe + '"'
$harnessCompileOutput = cmd /c $harnessCompile 2>&1
if ($LASTEXITCODE -ne 0) { Write-Output $harnessCompileOutput; throw 'settings harness compile failed' }
$harnessOutput = & $settingsHarnessExe 2>&1
$harnessOutput | ForEach-Object { Write-Output $_ }
$harnessExit = $LASTEXITCODE
Add-Content -Path $measurements -Value @('', '--- 96-DPI harness measurement (explicit; no 96-DPI display) ---') -Encoding UTF8
Add-Content -Path $measurements -Value $harnessOutput -Encoding UTF8

if ($probeExit -ne 0) { throw ("native PMv2 probe failed with exit " + $probeExit) }
if ($harnessExit -ne 0) { throw ("settings harness failed with exit " + $harnessExit) }
Write-Output ('measurements: ' + $measurements)
Write-Output 'PMV2 SETTINGS EVIDENCE COMPLETE'
