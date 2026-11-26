# Makes the release key that signs RemoteHelp updates. Run once, from the repo
# root in Windows PowerShell 5.1:
#   .\scripts\release-key.ps1 [-OutDir $HOME\RemoteHelp-release-key]
# It writes release.key (SECRET: only your Windows user can read it) and
# release.pub (public) into OutDir, and refuses to overwrite an existing key.
param([string]$OutDir = (Join-Path $HOME 'RemoteHelp-release-key'))
$ErrorActionPreference = 'Stop'

if (-not (Get-Command go -ErrorAction SilentlyContinue)) {
    $env:Path = "C:\Program Files\Go\bin;$env:Path"
}
if (-not (Get-Command go -ErrorAction SilentlyContinue)) {
    throw 'go not found: install Go or add it to PATH.'
}
if (-not (Test-Path 'go.mod')) {
    throw 'Run this script from the repo root (go.mod not found).'
}

& go run ./cmd/rhsign keygen --out $OutDir
if ($LASTEXITCODE -ne 0) { throw "rhsign keygen failed (exit $LASTEXITCODE)" }

$pub = (Get-Content -LiteralPath (Join-Path $OutDir 'release.pub') -Raw).Trim()
Write-Host @"

Next steps:
 1. Copy the folder $OutDir to two offline USB sticks.
    Whoever holds release.key can push code to every installed helper: keep it
    offline, and lose neither copy.
 2. Delete the folder from this PC.
 3. For EVERY build (so helpers trust your updates), set the public key:
      `$env:REMOTEHELP_RELEASE_PUB = '$pub'
 4. Only for release builds (.\scripts\build.ps1 -Release -Version 1.4.0), put the
    USB stick in and set the path of release.key:
      `$env:REMOTEHELP_RELEASE_KEY = 'E:\release.key'
"@
