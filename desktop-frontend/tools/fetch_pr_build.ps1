# Download the successful Windows verify build associated with the current PR head.
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidateRange(1, [int]::MaxValue)]
    [int]$Pr,
    [string]$BuildRoot = 'E:\khitmee-builds'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

Push-Location (Join-Path $PSScriptRoot '..')
try {
    $repoJson = gh repo view --json nameWithOwner
    if ($LASTEXITCODE -ne 0) { throw 'Could not resolve the repository using gh.' }
    $repo = ($repoJson | ConvertFrom-Json).nameWithOwner

    $prJson = gh pr view $Pr --repo $repo --json headRefOid,statusCheckRollup
    if ($LASTEXITCODE -ne 0) { throw "Could not read PR #$Pr in $repo." }
    $pullRequest = $prJson | ConvertFrom-Json
    $check = $pullRequest.statusCheckRollup | Where-Object {
        $_.__typename -eq 'CheckRun' -and
        $_.name -eq 'Build Windows desktop (verify)' -and
        $_.workflowName -eq 'Windows desktop build' -and
        $_.conclusion -eq 'SUCCESS'
    } | Select-Object -First 1
    if (!$check -or $check.detailsUrl -notmatch ('^https://github\.com/' + [regex]::Escape($repo) + '/actions/runs/(\d+)/job/\d+$')) {
        throw "PR #$Pr has no successful Windows verify build for its current head."
    }
    $runId = $Matches[1]
    $runJson = gh run view $runId --repo $repo --json headSha,event,workflowName
    if ($LASTEXITCODE -ne 0) { throw "Could not read workflow run $runId." }
    $run = $runJson | ConvertFrom-Json
    if ($run.headSha -ne $pullRequest.headRefOid -or $run.event -ne 'pull_request' -or $run.workflowName -ne 'Windows desktop build') {
        throw "Workflow run $runId does not match the current PR head."
    }

    $prRoot = Join-Path $BuildRoot "pr-$Pr"
    $destination = Join-Path $prRoot $runId
    if (!(Test-Path -LiteralPath $destination -PathType Container)) {
        $stage = Join-Path $prRoot ('.download-' + [guid]::NewGuid())
        New-Item -ItemType Directory -Path $stage -Force | Out-Null
        try {
            gh run download $runId --repo $repo --name khitmee-desktop-verify-win64 --dir $stage
            if ($LASTEXITCODE -ne 0) { throw "Could not download the verify artifact from run $runId." }
            if (!(Test-Path -LiteralPath (Join-Path $stage 'khitmee-desktop.exe') -PathType Leaf) -or
                !(Test-Path -LiteralPath (Join-Path $stage 'vcruntime140.dll') -PathType Leaf) -or
                !(Get-ChildItem -LiteralPath $stage -File -Filter 'libcrypto*.dll') -or
                !(Get-ChildItem -LiteralPath $stage -File -Filter 'libssl*.dll')) {
                throw "The verify artifact from run $runId is missing the executable or runtime DLLs."
            }
            # Directory.Move fails if another download already published this run.
            try { [IO.Directory]::Move($stage, $destination) } catch {
                if (!(Test-Path -LiteralPath $destination -PathType Container)) { throw }
            }
        } finally {
            if (Test-Path -LiteralPath $stage) {
                Get-ChildItem -LiteralPath $stage -File | Remove-Item
                Remove-Item -LiteralPath $stage
            }
        }
    }
    Join-Path $destination 'khitmee-desktop.exe'
} finally {
    Pop-Location
}
