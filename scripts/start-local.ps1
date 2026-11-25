# Runs RemoteHelp on this PC for testing: builds everything, creates a
# supporter account, configures `supporter`, and runs the relay in this
# window (Ctrl+C stops it). The helpee PC must be on the same network.
#
#   .\scripts\start-local.ps1                 # port 8080, account named after you
#   .\scripts\start-local.ps1 -Port 9000 -Name Tom
#   .\scripts\start-local.ps1 -SkipBuild      # reuse bin\ if the relay address is unchanged
param(
    [int]$Port = 8080,
    [string]$Name = $env:USERNAME,
    [switch]$SkipBuild
)
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot -Parent)

function Write-Step($text) { Write-Host "==> $text" -ForegroundColor Cyan }

# 1. Relay address the helpee PC will use: this PC's LAN address.
$net = Get-NetIPConfiguration |
    Where-Object { $_.IPv4DefaultGateway -and $_.NetAdapter.Status -eq 'Up' } |
    Select-Object -First 1
$ip = if ($net) { @($net.IPv4Address.IPAddress)[0] } else { $null }
if (-not $ip) {
    Write-Warning 'No network with a gateway found; using 127.0.0.1 (only this PC can connect).'
    $ip = '127.0.0.1'
}
$relayUrl = "ws://${ip}:$Port"
Write-Step "Relay address: $relayUrl"

# 2. Build (helper.exe has the relay address baked in, so rebuild when it changes).
$data = Join-Path (Get-Location) 'local'
New-Item -ItemType Directory -Force $data | Out-Null
$builtFor = Join-Path $data 'built-for.txt'
$lastUrl = if (Test-Path $builtFor) { (Get-Content $builtFor -Raw).Trim() } else { '' }
$haveBins = (Test-Path 'bin\relay.exe') -and (Test-Path 'bin\helper.exe') -and (Test-Path 'bin\supporter.exe')
if ($SkipBuild -and $haveBins -and $lastUrl -eq $relayUrl) {
    Write-Step 'Skipping build (bin\ is up to date for this address)'
} else {
    Write-Step 'Building into bin\'
    $env:REMOTEHELP_RELAY = $relayUrl
    & .\scripts\build.ps1
    Set-Content -Path $builtFor -Value $relayUrl -Encoding ascii
}
$relayExe = (Resolve-Path 'bin\relay.exe').Path
$supporterExe = (Resolve-Path 'bin\supporter.exe').Path
$helperExe = (Resolve-Path 'bin\helper.exe').Path

# 3. Supporter account on the local relay (accounts.json + token kept in .\local\).
$db = Join-Path $data 'accounts.json'
$tokenFile = Join-Path $data 'supporter-token.txt'
if ((Test-Path $db) -and (Test-Path $tokenFile)) {
    $token = (Get-Content $tokenFile -Raw).Trim()
    Write-Step 'Using the existing supporter account'
} else {
    $accountName = $Name
    for ($i = 2; $true; $i++) {
        $out = & $relayExe adduser --db $db --name $accountName 2>&1
        if ($LASTEXITCODE -eq 0) { break }
        if ($i -gt 9) { throw "relay adduser failed: $out" }
        $accountName = "$Name $i"
    }
    $token = ($out | Select-Object -Last 1).ToString().Trim()
    Set-Content -Path $tokenFile -Value $token -Encoding ascii
    Write-Step "Created supporter account '$accountName' (helpees see this name)"
}

# 4. Point `supporter` at this relay.
& $supporterExe init --relay $relayUrl --token $token | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'supporter init failed' }
Write-Step "Configured supporter ($env:APPDATA\RemoteHelp\supporter.json)"

# 5. What to do next.
$line = '-' * 72
Write-Host ''
Write-Host $line
Write-Host ' RemoteHelp is ready. Keep this window open while you test.' -ForegroundColor Green
Write-Host $line
Write-Host ' Helpee PC (same network):'
Write-Host "   copy $helperExe"
Write-Host '   to the helpee PC and run it. It connects to this relay automatically'
Write-Host '   and shows an 8-digit code in its window; click Allow there when the'
Write-Host '   supporter connects.'
Write-Host ''
Write-Host ' Claude Code on this PC (once):'
Write-Host "   claude mcp add --scope user remotehelp -- `"$supporterExe`" mcp"
Write-Host '   then tell Claude: "connect to code 1234 5678"'
Write-Host ''
Write-Host ' Without Claude:'
Write-Host "   `"$supporterExe`" shell 12345678     (the code, without spaces)"
Write-Host ''
Write-Host ' Firewall: if Windows asks about relay.exe, allow it on the network'
Write-Host ' type you are on (this PC''s Wi-Fi may be marked "Public").'
Write-Host $line
Write-Host ''

# 6. Run the relay in the foreground.
Write-Step "Starting relay on port $Port (Ctrl+C to stop)"
& $relayExe serve --db $db --listen ":$Port"
