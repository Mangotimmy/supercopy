<#
  clean.ps1 - Deep clean script for SuperCopy
  Removes cargo/rustc intermediates, target\, dist\, local logs and temp files.

  Usage:
    .\clean.ps1                 # clean everything (cargo clean + target\ + dist\ + *.log/*.tmp)
    .\clean.ps1 -WhatIf         # dry run: print what would be removed, change nothing
    .\clean.ps1 -KeepDist       # keep dist\ (a packaged SuperCopy.exe + checksums)
    .\clean.ps1 -KeepLogs       # keep workspace *.log / *.tmp files

  Exit code:
    0  everything was removed
    1  something could not be removed (the [FAIL] lines say what, and why)

  About errors: earlier versions ran with $ErrorActionPreference = 'SilentlyContinue', so a locked
  file or a missing cargo was swallowed and the script still printed success. Every step below now
  reports its real result. A blue screen ("BSOD") is a kernel bugcheck and can NOT be caused by a
  user-mode script like this one: if the PC reboots while a clean+rebuild runs, capture the bugcheck
  code (Event Viewer > Windows Logs > System > Kernel-Power, Event ID 41) - the heavy I/O is only
  the workload that exposes a failing disk/pagefile/RAM.
#>
[CmdletBinding(SupportsShouldProcess = $true, ConfirmImpact = 'Medium')]
param(
    [switch]$KeepDist,
    [switch]$KeepLogs
)

Set-StrictMode -Version Latest

$repoRoot = $PSScriptRoot
Set-Location -LiteralPath $repoRoot

$script:failures = New-Object 'System.Collections.Generic.List[string]'

function Write-Step { param([string]$Text) Write-Host "`n$Text" -ForegroundColor Cyan }
function Write-Ok   { param([string]$Text) Write-Host "  [OK]   $Text" -ForegroundColor Green }
function Write-Skip { param([string]$Text) Write-Host "  [SKIP] $Text" -ForegroundColor DarkGray }
function Write-Warn { param([string]$Text) Write-Host "  [WARN] $Text" -ForegroundColor Yellow }
function Write-Fail { param([string]$Text) Write-Host "  [FAIL] $Text" -ForegroundColor Red; $script:failures.Add($Text) }

# Removes a directory tree. Returns $true only when the path is gone afterwards.
# `cargo clean` may already have removed it, so a missing path counts as success.
function Remove-DirectoryTree {
    param([Parameter(Mandatory)][string]$Path)

    $full = [System.IO.Path]::GetFullPath($Path)
    if (-not (Test-Path -LiteralPath $full)) { return $true }

    $lastError = ''
    for ($attempt = 1; $attempt -le 3; $attempt++) {
        try {
            Remove-Item -LiteralPath $full -Recurse -Force -ErrorAction Stop
            $lastError = ''
            break
        } catch {
            $lastError = $_.Exception.Message
            Start-Sleep -Milliseconds 300
        }
    }

    if (-not (Test-Path -LiteralPath $full)) { return $true }

    $left = 0
    try { $left = (Get-ChildItem -LiteralPath $full -Recurse -Force -ErrorAction Stop | Measure-Object).Count } catch { }
    Write-Fail "$full could not be fully removed ($left entries left). Last error: $lastError"
    return $false
}

# Resolves the cargo output directory the same way build.ps1 does.
$targetDir = if ([string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) { 'target' } else { $env:CARGO_TARGET_DIR }
$targetFull = [System.IO.Path]::GetFullPath((Join-Path $repoRoot $targetDir))
$distFull = [System.IO.Path]::GetFullPath((Join-Path $repoRoot 'dist'))

Write-Host '== Cleaning SuperCopy Build & Cache Directories ==' -ForegroundColor Cyan
Write-Host "   workspace: $repoRoot" -ForegroundColor DarkGray

# 1. Terminate running instances before deleting binaries --------------------------------
Write-Step '1/5 Running SuperCopy processes'
$processes = @(Get-Process -Name 'SuperCopy', 'SuperCopyKeyGen', 'supercopy' -ErrorAction SilentlyContinue)
if ($processes.Count -eq 0) {
    Write-Ok 'No SuperCopy process is running.'
} elseif ($PSCmdlet.ShouldProcess(($processes | ForEach-Object { $_.Name } | Sort-Object -Unique) -join ', ', 'stop process')) {
    $names = ($processes | ForEach-Object { $_.Name } | Sort-Object -Unique) -join ', '
    try {
        $processes | Stop-Process -Force -ErrorAction Stop
        # Give Windows a moment to release the image and file handles.
        $deadline = (Get-Date).AddSeconds(5)
        while ((Get-Date) -lt $deadline -and @(Get-Process -Name 'SuperCopy', 'SuperCopyKeyGen', 'supercopy' -ErrorAction SilentlyContinue).Count -gt 0) {
            Start-Sleep -Milliseconds 100
        }
        Write-Ok "Stopped: $names"
    } catch {
        Write-Fail "Could not stop $names : $($_.Exception.Message)"
    }
} else {
    Write-Skip "Would stop: $(($processes | ForEach-Object { $_.Name } | Sort-Object -Unique) -join ', ')"
}

# 2. cargo clean (purges rustc/cargo intermediates) -------------------------------------
Write-Step '2/5 cargo clean'
$cargo = Get-Command 'cargo' -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $cargo) {
    Write-Warn "cargo was not found on PATH; removing '$targetDir' directly instead."
} elseif ($PSCmdlet.ShouldProcess($targetFull, "cargo clean (CARGO_TARGET_DIR=$targetDir)")) {
    & $cargo.Source clean
    $exitCode = $LASTEXITCODE
    if ($exitCode -eq 0) {
        Write-Ok 'cargo clean finished.'
    } else {
        Write-Warn "cargo clean exited with code $exitCode; removing '$targetDir' directly."
    }
} else {
    Write-Skip "Would run: cargo clean ($targetDir)"
}

# 3. Remove target\ if cargo left anything behind ---------------------------------------
Write-Step "3/5 $targetDir\"
if (Test-Path -LiteralPath $targetFull) {
    if ($PSCmdlet.ShouldProcess($targetFull, 'remove directory')) {
        if (Remove-DirectoryTree -Path $targetFull) { Write-Ok "$targetDir\ removed." }
    } else {
        Write-Skip "Would remove: $targetFull"
    }
} else {
    Write-Ok "$targetDir\ is already gone."
}

# 4. Remove dist\ (packaged exe + checksums), unless -KeepDist ---------------------------
Write-Step '4/5 dist\'
if ($KeepDist) {
    Write-Skip 'Keeping dist\ because -KeepDist was passed.'
} elseif (Test-Path -LiteralPath $distFull) {
    if ($PSCmdlet.ShouldProcess($distFull, 'remove directory')) {
        if (Remove-DirectoryTree -Path $distFull) { Write-Ok 'dist\ removed.' }
    } else {
        Write-Skip "Would remove: $distFull"
    }
} else {
    Write-Ok 'dist\ is already gone.'
}

# 5. Remove workspace *.log / *.tmp files, unless -KeepLogs -----------------------------
Write-Step '5/5 *.log and *.tmp files'
if ($KeepLogs) {
    Write-Skip 'Keeping *.log / *.tmp because -KeepLogs was passed.'
} else {
    $tempFiles = @(
        Get-ChildItem -LiteralPath $repoRoot -Recurse -File -Force -ErrorAction SilentlyContinue |
            Where-Object { $_.Extension -in @('.log', '.tmp') }
    )
    if ($tempFiles.Count -eq 0) {
        Write-Ok 'No *.log / *.tmp files found.'
    } elseif (-not $PSCmdlet.ShouldProcess($repoRoot, "delete $($tempFiles.Count) *.log/*.tmp file(s)")) {
        Write-Skip "Would delete $($tempFiles.Count) file(s)."
    } else {
        $locked = 0
        $removed = 0
        $firstError = ''
        foreach ($file in $tempFiles) {
            try {
                Remove-Item -LiteralPath $file.FullName -Force -ErrorAction Stop
                $removed++
            } catch {
                $locked++
                if ($firstError -eq '') { $firstError = "$($file.FullName) : $($_.Exception.Message)" }
            }
        }
        if ($locked -eq 0) {
            Write-Ok "Removed $removed file(s)."
        } else {
            # A log still held open by another process is normal; report it without failing the run.
            Write-Warn "Removed $removed file(s); $locked file(s) are in use and were kept. First error: $firstError"
        }
    }
}

# Summary --------------------------------------------------------------------------------
if ($WhatIfPreference) {
    Write-Host "`nDry run (-WhatIf): nothing was deleted. Rerun without -WhatIf to clean." -ForegroundColor Yellow
    $exitCode = 0
} elseif ($script:failures.Count -eq 0) {
    Write-Host "`nClean finished: build directories, compiler caches and output artifacts are gone." -ForegroundColor Green
    Write-Host 'Run .\build.ps1 to perform a fresh build.' -ForegroundColor Cyan
    $exitCode = 0
} else {
    Write-Host "`nClean finished with $($script:failures.Count) problem(s):" -ForegroundColor Red
    $script:failures | ForEach-Object { Write-Host "  - $_" -ForegroundColor Red }
    Write-Host 'Close whatever holds those paths (SuperCopy, Explorer preview, antivirus scan) and rerun.' -ForegroundColor Yellow
    $exitCode = 1
}

if ($MyInvocation.InvocationName -ne '.') { exit $exitCode }
