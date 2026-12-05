[CmdletBinding()]
param(
    [string]$SampleRoot = (Join-Path $env:TEMP 'SuperCopy-Bench'),
    [string]$Binary = '',
    [int]$LargeFileGiB = 4,
    [int]$SmallFileCount = 10000,
    [int]$Runs = 3,
    [int]$TimeoutSeconds = 1800,
    [int]$CooldownSeconds = 15,
    [switch]$Quick,
    [switch]$SkipBuild,
    [switch]$PrepareOnly,
    [switch]$UiOnly,
    [switch]$IncludeUi,
    [switch]$SkipWpr
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

if ($Quick) {
    $LargeFileGiB = 0
    $SmallFileCount = 10
}
if ($LargeFileGiB -lt 0 -or (-not $Quick -and $LargeFileGiB -lt 1) -or
    $SmallFileCount -lt 1 -or $Runs -lt 1 -or $TimeoutSeconds -lt 1 -or
    $CooldownSeconds -lt 0) {
    throw 'LargeFileGiB, SmallFileCount, Runs, and TimeoutSeconds must be positive; CooldownSeconds cannot be negative.'
}

$SampleRoot = [IO.Path]::GetFullPath($SampleRoot)
$repoRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$customBinary = $PSBoundParameters.ContainsKey('Binary') -and -not [string]::IsNullOrWhiteSpace($Binary)
if ($customBinary) {
    $Binary = [IO.Path]::GetFullPath($Binary)
}
else {
    $Binary = Join-Path $repoRoot 'target\release\supercopy.exe'
}
$samples = Join-Path $SampleRoot 'samples'
$largeDir = Join-Path $samples 'single'
$smallDir = Join-Path $samples $(if ($Quick) { 'small-quick' } else { 'small' })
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
if (-not $Quick) {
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
if ($Quick) {
    Write-Host 'Quick mode: skipping the large-file and manifest workloads; using ten 4 KiB files.'
}

if ($PrepareOnly) {
    return
}

if (-not $customBinary) {
    $needsBuild = -not (Test-Path -LiteralPath $Binary -PathType Leaf)
    if (-not $needsBuild) {
        $binaryTime = (Get-Item -LiteralPath $Binary).LastWriteTimeUtc
        $buildInputs = @(@(
            Get-ChildItem -LiteralPath (Join-Path $repoRoot 'src') -File -Recurse
            Get-Item -LiteralPath (Join-Path $repoRoot 'Cargo.toml')
            Get-Item -LiteralPath (Join-Path $repoRoot 'Cargo.lock') -ErrorAction SilentlyContinue
            Get-Item -LiteralPath (Join-Path $repoRoot 'build.rs') -ErrorAction SilentlyContinue
        ) | Where-Object { $_ -and $_.LastWriteTimeUtc -gt $binaryTime })
        $needsBuild = $buildInputs.Count -gt 0
    }
    if ($needsBuild -and -not $SkipBuild) {
        Write-Host "Release executable is missing or stale; building: $Binary"
        & cargo build --manifest-path (Join-Path $repoRoot 'Cargo.toml') --release --bin supercopy
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build --release --bin supercopy failed (exit $LASTEXITCODE)."
        }
    }
    elseif ($needsBuild) {
        Write-Warning 'Release executable is missing or stale; -SkipBuild was specified, so no build was run.'
    }
}
if (-not (Test-Path -LiteralPath $Binary -PathType Leaf)) {
    throw "Executable not found: $Binary"
}

$binaryMode = if ($Binary -match '[\\/]target[\\/]debug[\\/]') {
    'debug'
} elseif ($Binary -match '[\\/]target[\\/]release[\\/]') {
    'release'
} else {
    'custom/unknown'
}
$Binary = (Resolve-Path -LiteralPath $Binary).Path
Write-Host "Executable: $Binary (mode=$binaryMode)"

$runRoot = Join-Path $SampleRoot ('results-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
New-Item -ItemType Directory -Path $runRoot | Out-Null
$rows = [Collections.Generic.List[object]]::new()
$csvPath = Join-Path $runRoot 'results.csv'
$logicalProcessors = [Environment]::ProcessorCount
$executionOrder = 0

function New-IsolatedConfig {
    param([Parameter(Mandatory)][string]$Name)

    $root = Join-Path $runRoot ('isolated-config\' + $Name)
    if (Test-Path -LiteralPath $root) {
        throw "Refusing to reuse a non-empty isolated config directory: $root"
    }
    $appData = Join-Path $root 'roaming'
    $localAppData = Join-Path $root 'local'
    $profile = Join-Path $root 'profile'
    $jobLogs = Join-Path $root 'job-logs'
    foreach ($directory in @($appData, $localAppData, $profile, $jobLogs)) {
        New-Item -ItemType Directory -Path $directory -Force | Out-Null
    }

    $settingsDir = Join-Path $appData 'SuperCopy'
    New-Item -ItemType Directory -Path $settingsDir -Force | Out-Null
    $settings = [ordered]@{
        filterIncludeFiles = '*'
        filterExcludeFiles = ''
        filterExcludeFolders = ''
        filterMinSizeBytes = 0
        filterMaxSizeBytes = 0
        filterFromDate = ''
        filterToDate = ''
        speedLimitBytesPerSec = 0
        verifyByDefault = $false
        verifyPerfect = $false
        hashAlgo = 'xxh64'
        precheckDiskSpace = $false
        fileLogEnabled = $false
        errorLogEnabled = $false
    }
    $settingsPath = Join-Path $settingsDir 'settings.json'
    $json = ConvertTo-Json -InputObject $settings -Depth 4
    [IO.File]::WriteAllText($settingsPath, $json, [Text.UTF8Encoding]::new($false))
    [IO.File]::SetLastWriteTimeUtc($settingsPath, [DateTime]::UtcNow)

    $exeSettingsPath = Join-Path (Split-Path -Parent $Binary) 'SuperCopy.settings.json'
    if (Test-Path -LiteralPath $exeSettingsPath) {
        throw "Executable-adjacent settings could override isolated defaults; move it out of the way before benchmarking: $exeSettingsPath"
    }

    [pscustomobject]@{
        Root = $root
        AppData = $appData
        LocalAppData = $localAppData
        UserProfile = $profile
        JobLogs = $jobLogs
        SettingsPath = $settingsPath
    }
}

function Wait-BenchmarkCooldown {
    if ($script:executionOrder -gt 0 -and $CooldownSeconds -gt 0) {
        Write-Host "Cooldown: waiting $CooldownSeconds second(s) before the next workload."
        Start-Sleep -Seconds $CooldownSeconds
    }
}

function Invoke-Benchmark {
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][string[]]$Arguments,
        [Parameter(Mandatory)][long]$Bytes,
        [Parameter(Mandatory)][long]$Files,
        [Parameter(Mandatory)][string]$Destination,
        [Parameter(Mandatory)][string]$CacheState,
        [switch]$VerifyDestination,
        [switch]$CaptureProfile
    )

    Wait-BenchmarkCooldown
    $script:executionOrder++
    $config = New-IsolatedConfig -Name ('{0}-order-{1:D3}' -f $Name, $script:executionOrder)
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
    $startInfo.Environment['APPDATA'] = $config.AppData
    $startInfo.Environment['LOCALAPPDATA'] = $config.LocalAppData
    $startInfo.Environment['USERPROFILE'] = $config.UserProfile
    $startInfo.Environment['SUPERCOPY_JOB_LOG_DIR'] = $config.JobLogs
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
            ExecutablePath = $Binary
            BuildMode      = $binaryMode
            ExecutionOrder = $script:executionOrder
            CacheState     = $CacheState
            SettingsPath   = $config.SettingsPath
            CooldownSeconds = $CooldownSeconds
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

$headlessWorkloads = @()
$uiWorkloads = @()
if (-not $Quick) {
    $headlessWorkloads += [pscustomobject]@{ Name = 'large'; Source = $largeFile; Bytes = $expectedLargeBytes; Files = 1L }
    $uiWorkloads += [pscustomobject]@{ Name = 'large'; Source = $largeFile; Bytes = $expectedLargeBytes; Files = 1L }
}
$headlessWorkloads += [pscustomobject]@{ Name = 'small'; Source = $smallDir; Bytes = $expectedSmallBytes; Files = [long]$SmallFileCount }
$uiWorkloads += [pscustomobject]@{ Name = 'small'; Source = $smallDir; Bytes = $expectedSmallBytes; Files = [long]$SmallFileCount }

for ($run = 1; $run -le $Runs; $run++) {
    if (-not $UiOnly) {
        foreach ($workload in $headlessWorkloads) {
            $name = '{0}-headless-run-{1}' -f $workload.Name, $run
            $destination = Join-Path $runRoot "$name-dest"
            New-Item -ItemType Directory -Path $destination | Out-Null
            Invoke-Benchmark `
                -Name $name `
                -Arguments @('--sources', $workload.Source, '--dest', $destination, '--json-progress') `
                -Bytes $workload.Bytes `
                -Files $workload.Files `
                -Destination $destination `
                -CacheState 'uncontrolled; shared source; order recorded' `
                -VerifyDestination `
                -CaptureProfile:($run -eq 1)
        }
    }

    if ($IncludeUi) {
        foreach ($workload in $uiWorkloads) {
            $name = if ($run -eq 1) {
                '{0}-ui' -f $workload.Name
            } else {
                '{0}-ui-run-{1}' -f $workload.Name, $run
            }
            Write-Host "Starting visible UI benchmark '$name' (auto-confirm disabled, auto-close enabled)."
            $destination = Join-Path $runRoot "$name-dest"
            New-Item -ItemType Directory -Path $destination | Out-Null
            Invoke-Benchmark `
                -Name $name `
                -Arguments @('--sources', $workload.Source, '--dest', $destination, '--no-confirm', '--auto-close') `
                -Bytes $workload.Bytes `
                -Files $workload.Files `
                -Destination $destination `
                -CacheState 'uncontrolled; shared source; order recorded' `
                -VerifyDestination `
                -CaptureProfile:($run -eq 1)
        }
    }
}

if (-not $UiOnly -and -not $Quick) {
    $manifest = Join-Path $runRoot 'large-sha256-manifest.json'
    $manifestDestination = Join-Path $runRoot 'hash-output'
    New-Item -ItemType Directory -Path $manifestDestination | Out-Null
    Invoke-Benchmark `
        -Name 'large-sha256-manifest' `
        -Arguments @('--sources', $largeDir, '--manifest-create', $manifest) `
        -Bytes $expectedLargeBytes `
        -Files 1 `
        -Destination $manifestDestination `
        -CacheState 'uncontrolled; shared source; after transfer workloads' `
        -CaptureProfile
}

$rows | Export-Csv -LiteralPath $csvPath
Write-Host "Results: $csvPath"
Write-Host "WPR traces and stdout/stderr logs: $runRoot"
