# Makes the release key that signs NewHelp updates and stores it on GitHub. Run
# once, from the repo root in Windows PowerShell 5.1:
#   .\scripts\release-key.ps1
# The secret half goes straight from memory into the GitHub environment
# "release" (secret NEWHELP_RELEASE_SEED); it is never shown or written to
# disk, and GitHub never shows it again. The public half is written to
# release.pub: commit it, builds with a version have it built in.
#
# With a new key, installed programs accept no more updates until they are
# installed again by hand. So the script stops if there is a key already;
# -Replace makes a new one all the same.
param([switch]$Replace)
$ErrorActionPreference = 'Stop'
$repo = 'tomtomat0/newhelp'
$name = 'NEWHELP_RELEASE_SEED'

if (-not (Get-Command go -ErrorAction SilentlyContinue)) {
    $env:Path = "C:\Program Files\Go\bin;$env:Path"
}
foreach ($c in 'go', 'gh') {
    if (-not (Get-Command $c -ErrorAction SilentlyContinue)) { throw "$c not found: install it or add it to PATH." }
}
if (-not (Test-Path 'go.mod')) {
    throw 'Run this script from the repo root (go.mod not found).'
}

$secrets = @(& gh secret list -R $repo --env release --json name --jq '.[].name')
if ($LASTEXITCODE -ne 0) { throw 'GitHub has no environment "release", or gh is not signed in.' }
if (-not $Replace -and (($secrets -contains $name) -or (Test-Path release.pub))) {
    throw 'There is a release key already. A new one cuts every installed program off from updates; -Replace does it all the same.'
}

$tool = Join-Path ([IO.Path]::GetTempPath()) ('nhsign-' + [guid]::NewGuid().ToString('N') + '.exe')
$seed = $null
try {
    & go build -o $tool ./cmd/nhsign
    if ($LASTEXITCODE -ne 0) { throw "go build failed (exit $LASTEXITCODE)" }
    $seed = & $tool keygen --pub release.pub.new
    if ($LASTEXITCODE -ne 0) { throw "nhsign keygen failed (exit $LASTEXITCODE)" }
    $seed | & gh secret set $name -R $repo --env release
    if ($LASTEXITCODE -ne 0) { throw "gh secret set failed (exit $LASTEXITCODE): no key was stored" }
    Move-Item -Force release.pub.new release.pub
}
finally {
    $seed = $null
    Remove-Item -Force -ErrorAction SilentlyContinue $tool, release.pub.new
}
Write-Host 'The release key is on GitHub. Now commit and push release.pub.'
