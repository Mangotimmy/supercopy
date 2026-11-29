<#
.SYNOPSIS
    Regenerate the two SuperCopy end-user manual PDFs from their HTML sources.

.DESCRIPTION
    Renders docs/manual/SuperCopy-Manual-en.html and
    docs/manual/SuperCopy-Manual-zh-HK.html with headless Microsoft Edge (or Chrome
    as a fallback), writes the PDFs next to the HTML files, checks that each file is
    a real PDF larger than 60 KiB, and optionally runs verify-manual.py to check the
    page count and running footer.

    The HTML uses only local CSS (docs/manual/manual.css) and no external images.
    No packages are installed and no network access is used.

.EXAMPLE
    .\scripts\manual\make-manual.ps1

.NOTES
    The manual is part of the documentation tree. This script never builds or
    modifies the product source.
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$manualDir = Join-Path $repoRoot 'docs\manual'

$sources = @(
    [pscustomobject]@{
        Name = 'SuperCopy-Manual-en'
        Html = Join-Path $manualDir 'SuperCopy-Manual-en.html'
        Pdf  = Join-Path $manualDir 'SuperCopy-Manual-en.pdf'
    },
    [pscustomobject]@{
        Name = 'SuperCopy-Manual-zh-HK'
        Html = Join-Path $manualDir 'SuperCopy-Manual-zh-HK.html'
        Pdf  = Join-Path $manualDir 'SuperCopy-Manual-zh-HK.pdf'
    }
)

$edgePaths = @(
    'C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe',
    'C:\Program Files\Microsoft\Edge\Application\msedge.exe'
)
$chromePaths = @(
    'C:\Program Files\Google\Chrome\Application\chrome.exe',
    'C:\Program Files (x86)\Google\Chrome\Application\chrome.exe'
)

$browser = $edgePaths | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
if (-not $browser) {
    $browser = $chromePaths | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
}
if (-not $browser) {
    throw 'Neither Microsoft Edge nor Google Chrome was found. Install one of them or edit the browser paths in this script.'
}

foreach ($source in $sources) {
    if (-not (Test-Path -LiteralPath $source.Html)) {
        throw "HTML source not found: $($source.Html)"
    }
    if (-not (Test-Path -LiteralPath (Join-Path $manualDir 'manual.css'))) {
        throw "Stylesheet not found: $(Join-Path $manualDir 'manual.css')"
    }
}

Write-Host "SuperCopy manual build" -ForegroundColor Cyan
Write-Host "  Repository: $repoRoot"
Write-Host "  Browser:    $browser"
Write-Host ''

# A private profile keeps headless Edge from contending with an interactive browser
# session (which can otherwise leave the --print-to-pdf process waiting).
$profileDir = Join-Path $env:TEMP 'supercopy-manual-edge-profile'
New-Item -ItemType Directory -Force -Path $profileDir | Out-Null

$failed = @()
foreach ($source in $sources) {
    if (Test-Path -LiteralPath $source.Pdf) {
        Remove-Item -LiteralPath $source.Pdf -Force
    }

    $uri = [System.Uri]::new($source.Html).AbsoluteUri
    Write-Host "Rendering $($source.Name)..." -NoNewline

    $arguments = @(
        '--headless=new'
        '--disable-gpu'
        '--no-first-run'
        '--no-default-browser-check'
        '--no-pdf-header-footer'
        "--user-data-dir=$profileDir"
        "--print-to-pdf=$($source.Pdf)"
        $uri
    )
    & $browser @arguments 2>&1 | Out-Null

    # Edge normally writes the file before exiting. Give the file system a short
    # window to finish, and require a stable size rather than a fixed sleep.
    $size = 0
    for ($attempt = 0; $attempt -lt 100; $attempt++) {
        if (Test-Path -LiteralPath $source.Pdf) {
            $current = (Get-Item -LiteralPath $source.Pdf).Length
            if ($current -gt 0 -and $current -eq $size) { break }
            $size = $current
        }
        Start-Sleep -Milliseconds 100
    }

    if (-not (Test-Path -LiteralPath $source.Pdf)) {
        Write-Host ' FAILED' -ForegroundColor Red
        $failed += "$($source.Name): no PDF was written"
        continue
    }

    $bytes = [System.IO.File]::ReadAllBytes($source.Pdf)
    $header = [System.Text.Encoding]::ASCII.GetString($bytes, 0, [Math]::Min(5, $bytes.Length))
    if ($header -ne '%PDF-') {
        Write-Host ' FAILED' -ForegroundColor Red
        $failed += "$($source.Name): output is not a PDF (header '$header')"
        continue
    }
    if ($bytes.Length -le 60KB) {
        Write-Host ' FAILED' -ForegroundColor Red
        $failed += "$($source.Name): PDF is only $($bytes.Length) bytes (expected > 60 KiB)"
        continue
    }

    Write-Host (' OK  {0:N1} KiB' -f ($bytes.Length / 1KB)) -ForegroundColor Green
}

if ($failed.Count -gt 0) {
    Write-Host ''
    foreach ($message in $failed) { Write-Host "  - $message" -ForegroundColor Red }
    throw 'The manual build did not produce valid PDFs.'
}

Write-Host ''
$verifyScript = Join-Path $PSScriptRoot 'verify-manual.py'
$bundledPython = 'C:\Users\mangoau\.dsh\dsh-runtimes\dsh-primary-runtime\dependencies\python\python.exe'
$python = $null
if (Test-Path -LiteralPath $bundledPython) {
    $python = $bundledPython
} else {
    $command = Get-Command python -ErrorAction SilentlyContinue
    if ($command) { $python = $command.Source }
}

if ($python -and (Test-Path -LiteralPath $verifyScript)) {
    Write-Host 'Verifying page counts and running footers...' -ForegroundColor Cyan
    & $python $verifyScript $sources[0].Pdf $sources[1].Pdf
    if ($LASTEXITCODE -ne 0) {
        throw 'PDF verification failed.'
    }
} else {
    Write-Warning 'Python was not found; skipped the optional page-count/footer verification.'
    foreach ($source in $sources) {
        $length = (Get-Item -LiteralPath $source.Pdf).Length
        Write-Host ("  {0}: {1:N1} KiB" -f $source.Name, ($length / 1KB))
    }
}

Write-Host ''
Write-Host 'Manual PDFs are ready:' -ForegroundColor Green
foreach ($source in $sources) {
    $item = Get-Item -LiteralPath $source.Pdf
    Write-Host ("  {0}  ({1:N1} KiB)" -f $item.FullName, ($item.Length / 1KB))
}
