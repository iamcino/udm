# push-both.ps1 - push a branch and all tags to both public remotes
# (github: iamcino/udm, gitlab: cino-group/udm) and verify afterwards
# that both hosts agree on the branch tip and on every tag.
#
# Usage: tools\push-both.ps1 [-Branch <name>] [-RemoteA <name>] [-RemoteB <name>]
# Defaults: the current branch; the two remotes are resolved by URL
# (the remote pointing at github.com and the one pointing at
# gitlab.com), so the script works in any clone whatever the remotes
# are named there. -RemoteA / -RemoteB override the resolution.
# Exits 0 only when both remotes match exactly; any failed push or
# any divergence aborts with a loud error and exit code 1.
# No secrets in this file: git uses the existing credential helpers.

param(
    [string]$Branch = "",
    [string]$RemoteA = "",
    [string]$RemoteB = ""
)

$ErrorActionPreference = "Stop"

function Invoke-Git {
    param([string[]]$GitArgs)
    & git @GitArgs
    if ($LASTEXITCODE -ne 0) {
        throw "git $($GitArgs -join ' ') failed with exit code $LASTEXITCODE"
    }
}

function Get-RemoteByHost {
    param([string]$HostPart)
    $names = & git remote
    if ($LASTEXITCODE -ne 0) {
        throw "git remote failed with exit code $LASTEXITCODE"
    }
    foreach ($name in $names) {
        $url = & git remote get-url $name
        if ($LASTEXITCODE -eq 0 -and $url -like "*$HostPart*") {
            return $name.Trim()
        }
    }
    throw "no git remote points at $HostPart - add one or pass the remote name explicitly"
}

function Get-RemoteRefs {
    param([string]$Remote)
    $lines = & git ls-remote $Remote
    if ($LASTEXITCODE -ne 0) {
        throw "git ls-remote $Remote failed with exit code $LASTEXITCODE"
    }
    $map = @{}
    foreach ($line in $lines) {
        $parts = $line -split "\s+"
        if ($parts.Length -ge 2) {
            $map[$parts[1]] = $parts[0]
        }
    }
    return $map
}

if (-not $RemoteA) {
    $RemoteA = Get-RemoteByHost "github.com"
}
if (-not $RemoteB) {
    $RemoteB = Get-RemoteByHost "gitlab.com"
}

if (-not $Branch) {
    $Branch = (& git rev-parse --abbrev-ref HEAD)
    if ($LASTEXITCODE -ne 0 -or -not $Branch -or $Branch -eq "HEAD") {
        throw "cannot determine the current branch (detached HEAD?) - pass -Branch explicitly"
    }
    $Branch = $Branch.Trim()
}

Write-Host "Pushing branch '$Branch' and all tags to '$RemoteA' and '$RemoteB'..."
Invoke-Git @("push", $RemoteA, $Branch)
Invoke-Git @("push", $RemoteB, $Branch)
Invoke-Git @("push", $RemoteA, "--tags")
Invoke-Git @("push", $RemoteB, "--tags")

Write-Host "Verifying both remotes agree..."
$refsA = Get-RemoteRefs $RemoteA
$refsB = Get-RemoteRefs $RemoteB

$branchRef = "refs/heads/$Branch"
$tipA = $refsA[$branchRef]
$tipB = $refsB[$branchRef]
if (-not $tipA -or -not $tipB) {
    throw "DIVERGENCE: $branchRef missing after push ($RemoteA tip: $tipA / $RemoteB tip: $tipB)"
}
if ($tipA -ne $tipB) {
    throw "DIVERGENCE: $branchRef tip differs - $RemoteA has $tipA, $RemoteB has $tipB"
}

$tagRefs = @($refsA.Keys | Where-Object { $_ -like "refs/tags/*" } | Sort-Object)
foreach ($tag in $tagRefs) {
    if ($refsB[$tag] -ne $refsA[$tag]) {
        throw "DIVERGENCE: tag $tag differs - $RemoteA has $($refsA[$tag]), $RemoteB has $($refsB[$tag])"
    }
}
foreach ($tag in @($refsB.Keys | Where-Object { $_ -like "refs/tags/*" })) {
    if (-not $refsA.ContainsKey($tag)) {
        throw "DIVERGENCE: tag $tag exists on $RemoteB only"
    }
}

Write-Host "OK: $branchRef at $tipA on both remotes; $($tagRefs.Count) tag refs verified identical."
