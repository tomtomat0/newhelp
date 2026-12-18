# Publishes a version as a GitHub release; installed programs then update
# themselves to it. Run from the repo root in Windows PowerShell 5.1, on a
# clean, pushed main:
#   .\scripts\release.ps1 -Version 1.4.0 -KeyDir E:\NewHelp-release-key
# -KeyDir is the folder scripts\release-key.ps1 made (release.key and
# release.pub). The key only signs the manifests; it is never uploaded.
# -Notes FILE is the release text (default: GitHub makes one from the commits).
# -DryRun builds and signs into bin\github and stops there.
#
# The files have no relay built in, also if NEWHELP_RELAY is set: everyone
# can download them. An installed helper keeps its relay when it updates.
param(
    [Parameter(Mandatory = $true)][string]$Version,
    [string]$KeyDir = (Join-Path $HOME 'NewHelp-release-key'),
    [string]$Notes,
    [switch]$DryRun
)
$ErrorActionPreference = 'Stop'
$repo = 'tomtomat0/newhelp' # internal/update/latest.go has it too

function Invoke-Native($exe) {
    # git and gh write progress to stderr. With 'Stop' and redirected output
    # PowerShell 5.1 would end the script there; the exit code decides.
    $ErrorActionPreference = 'Continue'
    & $exe @args
    if ($LASTEXITCODE -ne 0) { throw "$exe $($args -join ' ') failed (exit $LASTEXITCODE)" }
}

if (-not (Test-Path 'go.mod')) { throw 'Run this script from the repo root (go.mod not found).' }
if ($Version -cnotmatch '^(0|[1-9][0-9]{0,4})(\.(0|[1-9][0-9]{0,4})){2}$' -or $Version -eq '0.0.0') {
    throw "Invalid version '$Version': want major.minor.patch, such as 1.4.0."
}
$tag = "v$Version"
$key = Join-Path $KeyDir 'release.key'
$pubFile = Join-Path $KeyDir 'release.pub'
foreach ($f in $key, $pubFile) {
    if (-not (Test-Path -LiteralPath $f -PathType Leaf)) { throw "$f not found. Plug in the USB stick, or make a key once with scripts\release-key.ps1." }
}
if ($Notes -and -not (Test-Path -LiteralPath $Notes -PathType Leaf)) { throw "$Notes not found." }

if (-not $DryRun) {
    if (Invoke-Native git status --porcelain) { throw 'There are uncommitted changes: commit them first.' }
    if ((Invoke-Native git branch --show-current) -ne 'main') { throw 'Switch to main first.' }
    Invoke-Native git fetch --quiet --tags origin main
    $head = Invoke-Native git rev-parse HEAD
    if ($head -ne (Invoke-Native git rev-parse origin/main)) { throw 'main and origin/main differ: push or pull first.' }
    Invoke-Native gh auth status | Out-Null
    # A tag on this very commit with no release is from a run that failed after
    # it made the tag: go on with it.
    $tagged = [bool](Invoke-Native git tag --list $tag)
    if ($tagged) {
        if ((Invoke-Native git rev-parse "$tag^{commit}") -ne $head) { throw "$tag exists already: choose a higher version." }
        $releases = @(Invoke-Native gh release list -R $repo --limit 1000 --json tagName --jq '.[].tagName')
        if ($releases -contains $tag) { throw "$tag is released already: choose a higher version." }
    }
    # A version that is not the highest would be "latest" but update nobody.
    foreach ($t in Invoke-Native git tag --list 'v*') {
        if ($t -ne $tag -and $t -match '^v(\d+\.\d+\.\d+)$' -and [version]$Matches[1] -ge [version]$Version) { throw "$t is not older than $tag." }
    }
}

$pub = (Get-Content -LiteralPath $pubFile -Raw).Trim()
$saved = @{}
foreach ($n in 'NEWHELP_RELAY', 'NEWHELP_RELEASE_PUB') { $saved[$n] = [Environment]::GetEnvironmentVariable($n) }
try {
    $env:NEWHELP_RELAY = $null
    $env:NEWHELP_RELEASE_PUB = $pub
    & (Join-Path $PSScriptRoot 'build.ps1') -Version $Version
}
finally {
    foreach ($n in $saved.Keys) { [Environment]::SetEnvironmentVariable($n, $saved[$n]) }
}
if (-not (Get-Command go -ErrorAction SilentlyContinue)) { $env:Path = "C:\Program Files\Go\bin;$env:Path" }

# The licences must match what was just built.
& (Join-Path $PSScriptRoot 'notices.ps1')
if (-not $DryRun -and (Invoke-Native git status --porcelain)) {
    throw 'THIRD_PARTY_NOTICES.txt was out of date and is updated now: commit and push it, then run this again.'
}

$dir = 'bin\github'
if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
New-Item -ItemType Directory -Force $dir | Out-Null
Copy-Item bin\NewHelp.exe, bin\supporter.exe, bin\relay.exe, bin\relay-linux-amd64, LICENSE, THIRD_PARTY_NOTICES.txt $dir
foreach ($p in @{ product = 'helper'; file = 'NewHelp.exe' }, @{ product = 'supporter'; file = 'supporter.exe' }) {
    $manifest = "$dir\$($p.product)-manifest.json"
    $url = "https://github.com/$repo/releases/download/$tag/$($p.file)"
    Invoke-Native go run ./cmd/nhsign sign --key $key --product $p.product --exe "$dir\$($p.file)" --version $Version --url $url --out $manifest
    Invoke-Native go run ./cmd/nhsign verify --pub $pub --product $p.product --manifest $manifest --exe "$dir\$($p.file)"
}
$sums = foreach ($f in 'NewHelp.exe', 'supporter.exe', 'relay.exe', 'relay-linux-amd64') {
    (Get-FileHash -Algorithm SHA256 "$dir\$f").Hash.ToLowerInvariant() + "  $f"
}
[IO.File]::WriteAllText((Join-Path (Get-Location) "$dir\SHA256SUMS.txt"), ($sums -join "`n") + "`n")

if ($DryRun) {
    Write-Host "Dry run: the release files are in $dir. Nothing was published."
    return
}

if (-not $tagged) { Invoke-Native git tag -a $tag -m "NewHelp $Version" }
Invoke-Native git push --quiet origin $tag
$files = (Get-ChildItem $dir -File).FullName
$text = @(if ($Notes) { '--notes-file', $Notes } else { '--generate-notes' })
# gh uploads into a draft and publishes it last: no PC sees half a release.
Invoke-Native gh release create $tag -R $repo --verify-tag --latest --title "NewHelp $Version" @text @files
Write-Host "Published $tag. Installed programs update themselves within about 6 hours."
