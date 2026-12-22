# Smoke gate for known post-Windows 7 startup dependencies.
[CmdletBinding()]
param([Parameter(Mandatory)][string[]]$Files)

$ErrorActionPreference = 'Stop'
$dumpbin = Get-Command dumpbin.exe -ErrorAction SilentlyContinue |
  Select-Object -First 1 -ExpandProperty Source
if (-not $dumpbin) {
  $vswhere = Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Microsoft Visual Studio/Installer/vswhere.exe'
  if (Test-Path -LiteralPath $vswhere) {
    $dumpbin = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -find 'VC\Tools\MSVC\**\bin\Hostx64\x64\dumpbin.exe' |
      Select-Object -First 1
  }
}
if (-not $dumpbin) { throw 'dumpbin.exe is required. Open a Visual Studio Developer PowerShell.' }
$unsupported = 'WaitOnAddress|WakeByAddressAll|WakeByAddressSingle|GetSystemTimePreciseAsFileTime|RoGetActivationFactory|RoInitialize|CoIncrementMTAUsage|GetDpiForWindow|GetDpiForSystem|GetSystemMetricsForDpi|AdjustWindowRectExForDpi|GetOverlappedResultEx|GetTempPath2W|SetThreadDescription|CreateFile2'
$unsupportedDll = 'api-ms-win-core-winrt(?:-[\w-]+)?\.dll|api-ms-win-core-synch-l1-2-0\.dll|dcomp\.dll|d3d11\.dll|d3dcompiler_47\.dll'
foreach ($file in $Files) {
  $resolved = (Resolve-Path -LiteralPath $file).Path
  $report = & $dumpbin /nologo /imports $resolved
  if ($LASTEXITCODE -ne 0) { throw "Import inspection failed for $file." }
  $imports = $report -join [Environment]::NewLine
  $imports = ($imports -split '(?im)^\s*Section contains the following delay load imports:', 2)[0]
  $bad = [regex]::Matches($imports, "(?im)^\s*(?:$unsupportedDll)\s*$|^\s*[0-9A-F]+\s+($unsupported)\s*$") |
    ForEach-Object { $_.Value.Trim() } | Sort-Object -Unique
  if ($bad) { throw "Post-Windows 7 static imports in $file - $($bad -join ', ')" }
  Write-Host "Checked Windows 7 startup imports in $file"
}
