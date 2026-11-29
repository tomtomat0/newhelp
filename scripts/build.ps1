# Builds RemoteHelp into bin\. Run from the repo root in Windows PowerShell 5.1:
#   $env:REMOTEHELP_RELAY = "wss://relay.example.com"   # baked into helper.exe
#   .\scripts\build.ps1 -Version 1.4.0
# -Version (or REMOTEHELP_VERSION) is the program version major.minor.patch
# built into every binary; without either it is 0.0.0.
# Optional: REMOTEHELP_SIGN_CERT (+ REMOTEHELP_SIGN_PASS) signs helper.exe and
# supporter.exe with signtool.
# REMOTEHELP_RELEASE_PUB (base64 public release key, from scripts\release-key.ps1)
# is built into helper.exe: it installs only updates signed by that key. Set it
# for every build.
# -Release (needs -Version other than 0.0.0, REMOTEHELP_RELEASE_PUB and
# REMOTEHELP_RELEASE_KEY, the path of release.key) also signs the update
# manifest: bin\release\manifest.json and bin\release\helper.exe, to be put in
# the relay's updates folder.
param([string]$Version = $env:REMOTEHELP_VERSION, [switch]$Release)
$ErrorActionPreference = 'Stop'

if (-not $Version) { $Version = '0.0.0' }
# As internal/version.Parse accepts: three numbers 0-99999, nothing else.
if ($Version -cnotmatch '^[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}$') {
    throw "Invalid version '$Version': want major.minor.patch, three numbers 0-99999, such as 1.4.0."
}
$versionFlag = "-X github.com/tomtomat0/newhelp/internal/version.Version=$Version"

# The release public key: base64 of 32 bytes, nothing else (it goes into -ldflags).
$releaseFlag = ''
if ($env:REMOTEHELP_RELEASE_PUB) {
    if ($env:REMOTEHELP_RELEASE_PUB -cnotmatch '^[A-Za-z0-9+/]{43}=$') {
        throw 'REMOTEHELP_RELEASE_PUB is not a release public key (base64 of 32 bytes): see scripts\release-key.ps1.'
    }
    $releaseFlag = "-X main.releaseKey=$env:REMOTEHELP_RELEASE_PUB"
}
if ($Release) {
    if ($Version -eq '0.0.0') { throw '-Release needs -Version (or REMOTEHELP_VERSION) other than 0.0.0.' }
    if (-not $env:REMOTEHELP_RELEASE_PUB) { throw '-Release needs REMOTEHELP_RELEASE_PUB (the public release key).' }
    if (-not $env:REMOTEHELP_RELEASE_KEY) { throw '-Release needs REMOTEHELP_RELEASE_KEY (the path of release.key).' }
    if (-not (Test-Path -LiteralPath $env:REMOTEHELP_RELEASE_KEY -PathType Leaf)) { throw "REMOTEHELP_RELEASE_KEY: $env:REMOTEHELP_RELEASE_KEY not found." }
}

if (-not (Get-Command go -ErrorAction SilentlyContinue)) {
    $env:Path = "C:\Program Files\Go\bin;$env:Path"
}
if (-not (Get-Command go -ErrorAction SilentlyContinue)) {
    throw 'go not found: install Go or add it to PATH.'
}
if (-not (Test-Path 'go.mod')) {
    throw 'Run this script from the repo root (go.mod not found).'
}

if (-not $env:REMOTEHELP_RELAY) {
    Write-Warning 'REMOTEHELP_RELAY is not set: helper.exe is built without a relay address and must be started with --relay URL.'
}

New-Item -ItemType Directory -Force bin | Out-Null

function Invoke-Go {
    & go @args
    if ($LASTEXITCODE -ne 0) { throw "go $($args -join ' ') failed (exit $LASTEXITCODE)" }
}

$savedOS = $env:GOOS
$savedArch = $env:GOARCH
try {
    $env:GOOS = 'windows'; $env:GOARCH = 'amd64'
    Invoke-Go build -trimpath -ldflags $versionFlag -o bin\relay.exe ./cmd/relay
    # Icons and version info: the Go linker picks up the .syso next to main.
    Invoke-Go run ./cmd/mkwinres -version $Version -desc RemoteHelp -orig helper.exe -connected -out cmd/helper/rsrc_windows_amd64.syso
    Invoke-Go run ./cmd/mkwinres -version $Version -desc 'RemoteHelp Supporter' -orig supporter.exe -out cmd/supporter/rsrc_windows_amd64.syso
    Invoke-Go build -trimpath -ldflags "-s -w -H windowsgui -X main.defaultRelay=$env:REMOTEHELP_RELAY $versionFlag $releaseFlag" -o bin\helper.exe ./cmd/helper
    Invoke-Go build -trimpath -ldflags "-s -w $versionFlag" -o bin\supporter.exe ./cmd/supporter

    $env:GOOS = 'linux'; $env:GOARCH = 'amd64'
    Invoke-Go build -trimpath -ldflags "-s -w $versionFlag" -o bin\relay-linux-amd64 ./cmd/relay
}
finally {
    $env:GOOS = $savedOS
    $env:GOARCH = $savedArch
    # Generated files, git-ignored; do not leave them in the tree.
    Remove-Item -Force -ErrorAction SilentlyContinue cmd\helper\rsrc_windows_amd64.syso, cmd\supporter\rsrc_windows_amd64.syso
}

if ($env:REMOTEHELP_SIGN_CERT) {
    foreach ($exe in 'bin\helper.exe', 'bin\supporter.exe') {
        & signtool sign /fd SHA256 /f $env:REMOTEHELP_SIGN_CERT /p $env:REMOTEHELP_SIGN_PASS /tr http://timestamp.digicert.com /td SHA256 $exe
        if ($LASTEXITCODE -ne 0) { throw "signtool failed for $exe (exit $LASTEXITCODE)" }
    }
}

# The client's download name (a copy of the signed helper.exe); helper.exe
# stays the build, update and -Release file.
Copy-Item -Force bin\helper.exe bin\RemoteHelp.exe

if ($Release) {
    # helper.exe is final now (signed by signtool above, if configured): the
    # manifest covers exactly these bytes.
    $dir = 'bin\release'
    if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
    New-Item -ItemType Directory -Force $dir | Out-Null
    Copy-Item bin\helper.exe "$dir\helper.exe"
    Invoke-Go run ./cmd/rhsign sign --key $env:REMOTEHELP_RELEASE_KEY --exe "$dir\helper.exe" --version $Version --out "$dir\manifest.json"
    # Also proves the key matches the public key built into helper.exe.
    Invoke-Go run ./cmd/rhsign verify --pub $env:REMOTEHELP_RELEASE_PUB --manifest "$dir\manifest.json" --exe "$dir\helper.exe"
    Write-Host "Release files for the relay's updates folder: $dir (manifest.json, helper.exe)."
}

Write-Host "Built version $Version."
Get-ChildItem bin | Select-Object Name, @{ n = 'SizeMB'; e = { [math]::Round($_.Length / 1MB, 2) } } | Format-Table -AutoSize
