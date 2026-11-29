<#
.SYNOPSIS
  Universal Git Push script usable in ANY Git repository.

.EXAMPLE
  .\git-push.ps1 -Message "feat: add multi-arch workflow"
  .\git-push.ps1 -RepoPath "C:\path\to\any-repo" -Message "release: v1.0.25" -Tag "v1.0.25" -PullRebase
  .\git-push.ps1 -DryRun -Message "test: preview commands"
#>
[CmdletBinding()]
param(
  [string]$RepoPath = (Get-Location).Path,
  [string]$Message = "",
  [string]$Branch = "",
  [string]$Remote = "origin",
  [string]$Tag = "",
  [switch]$PullRebase,
  [switch]$ForceWithLease,
  [switch]$DryRun
)

$ErrorActionPreference = 'Stop'

function Invoke-GitStep {
  param([string[]]$GitArgs)
  $cmdStr = "git " + ($GitArgs -join ' ')
  Write-Host ">> $cmdStr" -ForegroundColor Cyan
  if ($DryRun) {
    Write-Host "   [DryRun] skipped" -ForegroundColor DarkGray
    return
  }
  & git @GitArgs
  if ($LASTEXITCODE -ne 0) {
    throw "Git command failed (exit $LASTEXITCODE): $cmdStr"
  }
}

$resolved = (Resolve-Path $RepoPath).Path
Set-Location $resolved

$top = (& git rev-parse --show-toplevel 2>$null)
if ($LASTEXITCODE -ne 0 -or -not $top) {
  throw "Not a Git repository: $resolved"
}
Set-Location $top.Trim()
Write-Host "== Repository: $($top.Trim()) ==" -ForegroundColor Green

$curBranch = (& git rev-parse --abbrev-ref HEAD).Trim()
if ($Branch -and $Branch -ne $curBranch) {
  $exists = (& git branch --list $Branch)
  if ($exists) {
    Invoke-GitStep @("checkout", $Branch)
  } else {
    Invoke-GitStep @("checkout", "-b", $Branch)
  }
  $curBranch = $Branch
}
Write-Host "== Branch: $curBranch | Remote: $Remote ==" -ForegroundColor Yellow

$status = & git status --short
if ($status) {
  Write-Host $status
  if (-not $Message) {
    $Message = Read-Host "Enter commit message"
  }
  if (-not $Message.Trim()) {
    throw "Commit message cannot be empty when there are uncommitted changes."
  }
  Invoke-GitStep @("add", "-A")
  Invoke-GitStep @("commit", "-m", $Message.Trim())
} else {
  Write-Host "Working tree clean (nothing new to commit)." -ForegroundColor DarkGray
}

if ($PullRebase) {
  Invoke-GitStep @("pull", "--rebase", $Remote, $curBranch)
}

$pushArgs = @("push", "-u", $Remote, $curBranch)
if ($ForceWithLease) {
  $pushArgs += "--force-with-lease"
}
Invoke-GitStep $pushArgs

if ($Tag.Trim()) {
  $t = $Tag.Trim()
  Invoke-GitStep @("tag", "-f", $t)
  Invoke-GitStep @("push", $Remote, $t, "--force")
}

Write-Host "== Done! ==" -ForegroundColor Green
