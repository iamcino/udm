# push-both.ps1 - push a branch to both public remotes (the one
# pointing at github.com: iamcino/udm, and the one pointing at
# gitlab.com: cino-group/udm), sync any tags that are MISSING on a
# remote, and verify afterwards that both hosts agree on the branch
# tip and on the whole tag map.
#
# Usage: tools\push-both.ps1 [-Branch <name>] [-RemoteA <name>] [-RemoteB <name>]
# Defaults: the current branch; the two remotes are resolved by URL
# (github.com / gitlab.com), so the script works in any clone
# whatever the remotes are named there. -RemoteA / -RemoteB override
# the resolution.
#
# Tag policy: an existing tag is NEVER overwritten. Only tags
# missing on a remote are pushed there. The two remotes' tag maps
# must end up identical to each other; a local tag whose target
# differs from both remotes (the conversion-rewritten tags) is
# reported as a warning, not a failure.
#
# Exits 0 only when both remotes match; any failed push or any
# divergence between the remotes aborts with a loud error.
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

function Get-LocalTags {
    $map = @{}
    $lines = & git show-ref --tags
    if ($LASTEXITCODE -ne 0) {
        return $map
    }
    foreach ($line in $lines) {
        $parts = $line -split "\s+"
        if ($parts.Length -ge 2) {
            $map[$parts[1]] = $parts[0]
        }
    }
    return $map
}

function Sync-MissingTags {
    param([string]$Remote, [hashtable]$RemoteRefs, [hashtable]$LocalTags)
    $missing = @()
    foreach ($ref in $LocalTags.Keys) {
        if (-not $RemoteRefs.ContainsKey($ref)) {
            $missing += $ref
        }
    }
    if ($missing.Count -gt 0) {
        Write-Host "Pushing $($missing.Count) missing tag(s) to '$Remote': $($missing -join ', ')"
        $args = @("push", $Remote) + $missing
        Invoke-Git $args
    }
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

Write-Host "Pushing branch '$Branch' to '$RemoteA' and '$RemoteB'..."
Invoke-Git @("push", $RemoteA, $Branch)
Invoke-Git @("push", $RemoteB, $Branch)

$localTags = Get-LocalTags
Sync-MissingTags $RemoteA (Get-RemoteRefs $RemoteA) $localTags
Sync-MissingTags $RemoteB (Get-RemoteRefs $RemoteB) $localTags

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

$tagKeys = @{}
foreach ($k in $refsA.Keys) { if ($k -like "refs/tags/*") { $tagKeys[$k] = $true } }
foreach ($k in $refsB.Keys) { if ($k -like "refs/tags/*") { $tagKeys[$k] = $true } }
foreach ($tag in $tagKeys.Keys) {
    if ($refsA[$tag] -ne $refsB[$tag]) {
        throw "DIVERGENCE: tag $tag differs between remotes - $RemoteA has $($refsA[$tag]), $RemoteB has $($refsB[$tag])"
    }
}

foreach ($ref in $localTags.Keys) {
    $remoteVal = $refsA[$ref]
    if ($remoteVal -and $remoteVal -ne $localTags[$ref]) {
        Write-Warning "local tag $ref points at $($localTags[$ref]) but both remotes carry $remoteVal (kept as-is; local tag not pushed)"
    }
}

Write-Host "OK: $branchRef at $tipA on both remotes; $($tagKeys.Count) tag refs identical between remotes."
