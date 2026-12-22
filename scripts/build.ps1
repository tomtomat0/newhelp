# Builds NewHelp into bin\. Run from the repo root in Windows PowerShell 5.1:
#   .\scripts\build.ps1
#   $env:NEWHELP_RELAY = "wss://relay.example.com"   # optional, baked into helper.exe
#   .\scripts\build.ps1 -Version 1.4.0
# Without NEWHELP_RELAY, helper.exe works in the local network only (or with
# --relay URL).
# -Version (or NEWHELP_VERSION) is the program version major.minor.patch
# built into every binary; without either it is 0.0.0.
# Optional: NEWHELP_SIGN_CERT (+ NEWHELP_SIGN_PASS) signs helper.exe and
# supporter.exe with signtool.
# A build with a version has the public release key in release.pub built into
# helper.exe and supporter.exe: they update themselves to releases signed with
# that key. NEWHELP_RELEASE_PUB is used instead, if set. A build without a
# version (for development) has no key and never updates.
# -Release (needs -Version other than 0.0.0, the public key and
# NEWHELP_RELEASE_KEY, the path of release.key) also signs the update
# manifest: bin\release\manifest.json and bin\release\helper.exe, to be put in
# the relay's updates folder. GitHub releases are
# made by .github\workflows\release.yml.
# The relay for a Linux server is built on Linux: scripts/build-relay-linux.sh.
param([string]$Version = $env:NEWHELP_VERSION, [switch]$Release)
$ErrorActionPreference = 'Stop'

if (-not $Version) { $Version = '0.0.0' }
# As nh_core::version::parse accepts: three numbers 0-99999, nothing else.
if ($Version -cnotmatch '^[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}$') {
    throw "Invalid version '$Version': want major.minor.patch, three numbers 0-99999, such as 1.4.0."
}

# The release public key: base64 of 32 bytes, nothing else.
$releasePub = $env:NEWHELP_RELEASE_PUB
if (-not $releasePub -and $Version -ne '0.0.0' -and (Test-Path release.pub)) {
    $releasePub = (Get-Content release.pub -Raw).Trim()
}
if ($releasePub -and $releasePub -cnotmatch '^[A-Za-z0-9+/]{43}=$') {
    throw 'NEWHELP_RELEASE_PUB (or release.pub) is not a release public key (base64 of 32 bytes).'
}
if ($Release) {
    if ($Version -eq '0.0.0') { throw '-Release needs -Version (or NEWHELP_VERSION) other than 0.0.0.' }
    if (-not $releasePub) { throw '-Release needs release.pub or NEWHELP_RELEASE_PUB (the public release key).' }
    if (-not $env:NEWHELP_RELEASE_KEY) { throw '-Release needs NEWHELP_RELEASE_KEY (the path of release.key).' }
    if (-not (Test-Path -LiteralPath $env:NEWHELP_RELEASE_KEY -PathType Leaf)) { throw "NEWHELP_RELEASE_KEY: $env:NEWHELP_RELEASE_KEY not found." }
}

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    $env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
}
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw 'cargo not found: install Rust from https://rustup.rs (with the Visual Studio C++ build tools).'
}
if (-not (Test-Path 'Cargo.lock')) {
    throw 'Run this script from the repo root (Cargo.lock not found).'
}
if (-not $env:NEWHELP_RELAY) {
    Write-Host 'NEWHELP_RELAY is not set: helper.exe works in the local network, and over the internet only with --relay URL.'
}

function Invoke-Checked($exe) {
    & $exe @args
    if ($LASTEXITCODE -ne 0) { throw "$exe $($args -join ' ') failed (exit $LASTEXITCODE)" }
}

$target = 'x86_64-pc-windows-msvc'
$saved = $env:NEWHELP_VERSION, $env:NEWHELP_RELEASE_PUB
try {
    # The crates read these when they are compiled.
    $env:NEWHELP_VERSION = $Version
    $env:NEWHELP_RELEASE_PUB = $releasePub
    Invoke-Checked cargo build --release --locked --target $target -p nh-relay -p helper -p supporter -p nhsign
}
finally {
    $env:NEWHELP_VERSION, $env:NEWHELP_RELEASE_PUB = $saved
}
$out = "target\$target\release"
New-Item -ItemType Directory -Force bin | Out-Null
Copy-Item -Force "$out\relay.exe", "$out\helper.exe", "$out\supporter.exe" bin

if ($env:NEWHELP_SIGN_CERT) {
    foreach ($exe in 'bin\helper.exe', 'bin\supporter.exe') {
        & signtool sign /fd SHA256 /f $env:NEWHELP_SIGN_CERT /p $env:NEWHELP_SIGN_PASS /tr http://timestamp.digicert.com /td SHA256 $exe
        if ($LASTEXITCODE -ne 0) { throw "signtool failed for $exe (exit $LASTEXITCODE)" }
    }
}

# The client's download name (a copy of the signed helper.exe); helper.exe
# stays the build, update and -Release file.
Copy-Item -Force bin\helper.exe bin\NewHelp.exe

if ($Release) {
    # helper.exe is final now (signed by signtool above, if configured): the
    # manifest covers exactly these bytes.
    $dir = 'bin\release'
    if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
    New-Item -ItemType Directory -Force $dir | Out-Null
    Copy-Item bin\helper.exe "$dir\helper.exe"
    Invoke-Checked "$out\nhsign.exe" sign --key $env:NEWHELP_RELEASE_KEY --exe "$dir\helper.exe" --version $Version --out "$dir\manifest.json"
    # Also proves the key matches the public key built into helper.exe.
    Invoke-Checked "$out\nhsign.exe" verify --pub $releasePub --manifest "$dir\manifest.json" --exe "$dir\helper.exe"
    Write-Host "Release files for the relay's updates folder: $dir (manifest.json, helper.exe)."
}

Write-Host "Built version $Version."
Get-ChildItem bin | Select-Object Name, @{ n = 'SizeMB'; e = { [math]::Round($_.Length / 1MB, 2) } } | Format-Table -AutoSize
