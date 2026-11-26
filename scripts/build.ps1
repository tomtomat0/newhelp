# Builds RemoteHelp into bin\. Run from the repo root in Windows PowerShell 5.1:
#   $env:REMOTEHELP_RELAY = "wss://relay.example.com"   # baked into helper.exe
#   .\scripts\build.ps1 -Version 1.4.0
# -Version (or REMOTEHELP_VERSION) is the program version major.minor.patch
# built into every binary; without either it is 0.0.0.
# Optional: REMOTEHELP_SIGN_CERT (+ REMOTEHELP_SIGN_PASS) signs helper.exe and
# supporter.exe with signtool.
param([string]$Version = $env:REMOTEHELP_VERSION)
$ErrorActionPreference = 'Stop'

if (-not $Version) { $Version = '0.0.0' }
# As internal/version.Parse accepts: three numbers 0-99999, nothing else.
if ($Version -cnotmatch '^[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}$') {
    throw "Invalid version '$Version': want major.minor.patch, three numbers 0-99999, such as 1.4.0."
}
$versionFlag = "-X github.com/tomtomat0/newhelp/internal/version.Version=$Version"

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
    Invoke-Go build -trimpath -ldflags "-s -w -H windowsgui -X main.defaultRelay=$env:REMOTEHELP_RELAY $versionFlag" -o bin\helper.exe ./cmd/helper
    Invoke-Go build -trimpath -ldflags "-s -w $versionFlag" -o bin\supporter.exe ./cmd/supporter

    $env:GOOS = 'linux'; $env:GOARCH = 'amd64'
    Invoke-Go build -trimpath -ldflags "-s -w $versionFlag" -o bin\relay-linux-amd64 ./cmd/relay
}
finally {
    $env:GOOS = $savedOS
    $env:GOARCH = $savedArch
}

if ($env:REMOTEHELP_SIGN_CERT) {
    foreach ($exe in 'bin\helper.exe', 'bin\supporter.exe') {
        & signtool sign /fd SHA256 /f $env:REMOTEHELP_SIGN_CERT /p $env:REMOTEHELP_SIGN_PASS /tr http://timestamp.digicert.com /td SHA256 $exe
        if ($LASTEXITCODE -ne 0) { throw "signtool failed for $exe (exit $LASTEXITCODE)" }
    }
}

Write-Host "Built version $Version."
Get-ChildItem bin | Select-Object Name, @{ n = 'SizeMB'; e = { [math]::Round($_.Length / 1MB, 2) } } | Format-Table -AutoSize
