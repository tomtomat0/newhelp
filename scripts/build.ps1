# Builds RemoteHelp into bin\. Run from the repo root in Windows PowerShell 5.1:
#   $env:REMOTEHELP_RELAY = "wss://relay.example.com"   # baked into helper.exe
#   .\scripts\build.ps1
# Optional: REMOTEHELP_SIGN_CERT (+ REMOTEHELP_SIGN_PASS) signs helper.exe and
# supporter.exe with signtool.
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
    Invoke-Go build -trimpath -o bin\relay.exe ./cmd/relay
    Invoke-Go build -trimpath -ldflags "-s -w -H windowsgui -X main.defaultRelay=$env:REMOTEHELP_RELAY" -o bin\helper.exe ./cmd/helper
    Invoke-Go build -trimpath -ldflags '-s -w' -o bin\supporter.exe ./cmd/supporter

    $env:GOOS = 'linux'; $env:GOARCH = 'amd64'
    Invoke-Go build -trimpath -ldflags '-s -w' -o bin\relay-linux-amd64 ./cmd/relay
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

Get-ChildItem bin | Select-Object Name, @{ n = 'SizeMB'; e = { [math]::Round($_.Length / 1MB, 2) } } | Format-Table -AutoSize
