[CmdletBinding()]
param(
    [string]$SampleRoot = (Join-Path $env:TEMP 'SuperCopy-Bench'),
    [string]$Binary = (Join-Path $PSScriptRoot '..\target\release\supercopy.exe'),
    [int]$LargeFileGiB = 4,
    [int]$SmallFileCount = 10000,
    [int]$Runs = 3,
    [int]$TimeoutSeconds = 1800,
    [switch]$PrepareOnly,
    [switch]$UiOnly,
    [switch]$IncludeUi,
    [switch]$SkipWpr
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

if ($LargeFileGiB -lt 1 -or $SmallFileCount -lt 1 -or $Runs -lt 1 -or
    $TimeoutSeconds -lt 1) {
    throw 'LargeFileGiB, SmallFileCount, Runs, and TimeoutSeconds must all be positive.'
}

$SampleRoot = [IO.Path]::GetFullPath($SampleRoot)
$Binary = [IO.Path]::GetFullPath($Binary)
$samples = Join-Path $SampleRoot 'samples'
$largeDir = Join-Path $samples 'single'
$smallDir = Join-Path $samples 'small'
$largeFile = Join-Path $largeDir 'payload.bin'
$expectedLargeBytes = [long]$LargeFileGiB * 1GB
$expectedSmallBytes = [long]$SmallFileCount * 4096

function New-DeterministicFile {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][long]$Length,
        [Parameter(Mandatory)][int]$Seed
    )

    $stream = [IO.File]::Open(
        $Path,
        [IO.FileMode]::CreateNew,
        [IO.FileAccess]::Write,
        [IO.FileShare]::None
    )
    try {
        $random = [Random]::new($Seed)
        $buffer = [byte[]]::new(1MB)
        $remaining = $Length
        while ($remaining -gt 0) {
            $random.NextBytes($buffer)
            $count = [int][Math]::Min([long]$buffer.Length, $remaining)
            $stream.Write($buffer, 0, $count)
            $remaining -= $count
        }
    }
    finally {
        $stream.Dispose()
    }
}

New-Item -ItemType Directory -Force -Path $SampleRoot | Out-Null
New-Item -ItemType Directory -Force -Path $largeDir | Out-Null
if (Test-Path $largeFile) {
    if ((Get-Item $largeFile).Length -ne $expectedLargeBytes) {
        throw "Existing sample has the wrong size; refusing to overwrite: $largeFile"
    }
}
else {
    Write-Host "Generating $LargeFileGiB GiB deterministic random sample: $largeFile"
    New-DeterministicFile -Path $largeFile -Length $expectedLargeBytes -Seed 1504
}

if (Test-Path $smallDir) {
    $smallFiles = @(Get-ChildItem -LiteralPath $smallDir -File)
    if ($smallFiles.Count -ne $SmallFileCount -or
        @($smallFiles | Where-Object Length -ne 4096).Count -ne 0) {
        throw "Existing small-file sample is incomplete or unexpected; refusing to overwrite: $smallDir"
    }
}
else {
    New-Item -ItemType Directory -Path $smallDir | Out-Null
    Write-Host "Generating $SmallFileCount deterministic 4 KiB samples in: $smallDir"
    for ($i = 0; $i -lt $SmallFileCount; $i++) {
        $name = 'file-{0:D5}.bin' -f $i
        New-DeterministicFile `
            -Path (Join-Path $smallDir $name) `
            -Length 4096 `
            -Seed (1505 + $i)
    }
}

Write-Host ("Samples ready: large={0:N0} bytes; small={1:N0} files / {2:N0} bytes" -f
    $expectedLargeBytes, $SmallFileCount, $expectedSmallBytes)

if ($PrepareOnly) {
    return
}
if (-not (Test-Path $Binary -PathType Leaf)) {
    throw "Release executable not found. Build it first with: cargo build --release --bin supercopy"
}

$runRoot = Join-Path $SampleRoot ('results-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
New-Item -ItemType Directory -Path $runRoot | Out-Null
$rows = [Collections.Generic.List[object]]::new()
$csvPath = Join-Path $runRoot 'results.csv'
$logicalProcessors = [Environment]::ProcessorCount

function Invoke-Benchmark {
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][string[]]$Arguments,
        [Parameter(Mandatory)][long]$Bytes,
        [Parameter(Mandatory)][long]$Files,
        [Parameter(Mandatory)][string]$Destination,
        [switch]$VerifyDestination,
        [switch]$CaptureProfile
    )

    $stdoutPath = Join-Path $runRoot "$Name.stdout.txt"
    $stderrPath = Join-Path $runRoot "$Name.stderr.txt"
    $tracePath = Join-Path $runRoot "$Name.etl"
    $profileActive = $false

    if ($CaptureProfile -and -not $SkipWpr) {
        if (-not (Get-Command wpr.exe -ErrorAction SilentlyContinue)) {
            throw 'Windows Performance Recorder (wpr.exe) is not available on PATH.'
        }
        & wpr.exe -start GeneralProfile -start Network -filemode | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "WPR failed to start for '$Name' (exit $LASTEXITCODE)."
        }
        $profileActive = $true
    }

    $process = [Diagnostics.Process]::new()
    $startInfo = [Diagnostics.ProcessStartInfo]::new()
    $startInfo.FileName = $Binary
    $startInfo.UseShellExecute = $false
    $startInfo.CreateNoWindow = $true
    $startInfo.RedirectStandardOutput = $true
    $startInfo.RedirectStandardError = $true
    foreach ($argument in $Arguments) {
        $startInfo.ArgumentList.Add($argument)
    }
    $process.StartInfo = $startInfo

    try {
        $timer = [Diagnostics.Stopwatch]::StartNew()
        if (-not $process.Start()) {
            throw "Could not start $Binary"
        }
        $stdoutTask = $process.StandardOutput.ReadToEndAsync()
        $stderrTask = $process.StandardError.ReadToEndAsync()
        $timeoutMilliseconds = [int][Math]::Min(
            [long]$TimeoutSeconds * 1000,
            [int]::MaxValue
        )
        if (-not $process.WaitForExit($timeoutMilliseconds)) {
            $process.Kill($true)
            $process.WaitForExit()
            throw "'$Name' exceeded the $TimeoutSeconds-second timeout."
        }
        $timer.Stop()

        $stdout = $stdoutTask.GetAwaiter().GetResult()
        $stderr = $stderrTask.GetAwaiter().GetResult()
        [IO.File]::WriteAllText($stdoutPath, $stdout, [Text.UTF8Encoding]::new($false))
        [IO.File]::WriteAllText($stderrPath, $stderr, [Text.UTF8Encoding]::new($false))
        if ($process.ExitCode -ne 0) {
            throw "'$Name' exited with code $($process.ExitCode): $stderr"
        }

        if ($VerifyDestination) {
            $outputFiles = @(Get-ChildItem -LiteralPath $Destination -File -Recurse)
            $outputBytes = [long](($outputFiles | Measure-Object -Property Length -Sum).Sum)
            if ($outputFiles.Count -ne $Files -or $outputBytes -ne $Bytes) {
                throw "'$Name' output mismatch: expected $Files files / $Bytes bytes; " +
                    "found $($outputFiles.Count) files / $outputBytes bytes."
            }
        }

        $seconds = [Math]::Max($timer.Elapsed.TotalSeconds, 0.001)
        $cpuPercent = 100.0 * $process.TotalProcessorTime.TotalSeconds /
            ($seconds * $logicalProcessors)
        $row = [pscustomobject]@{
            Workload       = $Name
            Bytes          = $Bytes
            Files          = $Files
            ElapsedSeconds = [Math]::Round($seconds, 3)
            MiBPerSecond   = [Math]::Round($Bytes / 1MB / $seconds, 2)
            FilesPerSecond = [Math]::Round($Files / $seconds, 2)
            CpuPercent     = [Math]::Round($cpuPercent, 2)
            ExitCode       = $process.ExitCode
            Trace          = if ($profileActive) { $tracePath } else { '' }
        }
        $rows.Add($row)
        $rows | Export-Csv -LiteralPath $csvPath
        $row
    }
    finally {
        $process.Dispose()
        if ($profileActive) {
            & wpr.exe -stop $tracePath "SuperCopy baseline: $Name" | Out-Null
            if ($LASTEXITCODE -ne 0) {
                throw "WPR failed to save trace '$tracePath' (exit $LASTEXITCODE)."
            }
        }
    }
}

$workloads = @(
    [pscustomobject]@{ Name = 'large-headless'; Source = $largeFile; Bytes = $expectedLargeBytes; Files = 1L },
    [pscustomobject]@{ Name = 'small-headless'; Source = $smallDir; Bytes = $expectedSmallBytes; Files = [long]$SmallFileCount }
)

if (-not $UiOnly) {
    foreach ($workload in $workloads) {
        for ($run = 1; $run -le $Runs; $run++) {
            $name = '{0}-run-{1}' -f $workload.Name, $run
            $destination = Join-Path $runRoot "$name-dest"
            New-Item -ItemType Directory -Path $destination | Out-Null
            Invoke-Benchmark `
                -Name $name `
                -Arguments @('--sources', $workload.Source, '--dest', $destination, '--json-progress') `
                -Bytes $workload.Bytes `
                -Files $workload.Files `
                -Destination $destination `
                -VerifyDestination `
                -CaptureProfile:($run -eq 1)
        }
    }

    $manifest = Join-Path $runRoot 'large-sha256-manifest.json'
    $manifestDestination = Join-Path $runRoot 'hash-output'
    New-Item -ItemType Directory -Path $manifestDestination | Out-Null
    Invoke-Benchmark `
        -Name 'large-sha256-manifest' `
        -Arguments @('--sources', $largeDir, '--manifest-create', $manifest) `
        -Bytes $expectedLargeBytes `
        -Files 1 `
        -Destination $manifestDestination `
        -CaptureProfile
}

if ($IncludeUi) {
    foreach ($workload in @(
        [pscustomobject]@{ Name = 'large-ui'; Source = $largeFile; Bytes = $expectedLargeBytes; Files = 1L },
        [pscustomobject]@{ Name = 'small-ui'; Source = $smallDir; Bytes = $expectedSmallBytes; Files = [long]$SmallFileCount }
    )) {
        Write-Host "Starting visible UI benchmark '$($workload.Name)' (auto-confirm disabled, auto-close enabled)."
        $destination = Join-Path $runRoot "$($workload.Name)-dest"
        New-Item -ItemType Directory -Path $destination | Out-Null
        Invoke-Benchmark `
            -Name $workload.Name `
            -Arguments @('--sources', $workload.Source, '--dest', $destination, '--no-confirm', '--auto-close') `
            -Bytes $workload.Bytes `
            -Files $workload.Files `
            -Destination $destination `
            -VerifyDestination `
            -CaptureProfile
    }
}

$rows | Export-Csv -LiteralPath $csvPath
Write-Host "Results: $csvPath"
Write-Host "WPR traces and stdout/stderr logs: $runRoot"
