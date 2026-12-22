# Builds NewHelp for use in the local network and says what to do next. No
# relay, account or setup is needed there: the programs find each other.
#
#   .\scripts\start-local.ps1
#   .\scripts\start-local.ps1 -SkipBuild      # reuse bin\
param([switch]$SkipBuild)
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot -Parent)

if (-not ($SkipBuild -and (Test-Path 'bin\NewHelp.exe') -and (Test-Path 'bin\supporter.exe'))) {
    Write-Host '==> Building into bin\' -ForegroundColor Cyan
    & .\scripts\build.ps1
}
$supporterExe = (Resolve-Path 'bin\supporter.exe').Path
$helperExe = (Resolve-Path 'bin\NewHelp.exe').Path

$line = '-' * 72
Write-Host ''
Write-Host $line
Write-Host ' NewHelp is ready.' -ForegroundColor Green
Write-Host $line
Write-Host ' The PC that needs help (same network):'
Write-Host "   copy $helperExe"
Write-Host '   to it and run it. It shows an 8-digit code; click Allow there when the'
Write-Host '   supporter connects.'
Write-Host ''
Write-Host ' Claude Code on this PC (once):'
Write-Host "   claude mcp add --scope user newhelp -- `"$supporterExe`" mcp"
Write-Host '   then tell Claude: "connect to code 1234 5678"'
Write-Host ''
Write-Host ' Without Claude:'
Write-Host "   `"$supporterExe`" nearby             (who is waiting for help here)"
Write-Host "   `"$supporterExe`" shell 12345678     (the code, without spaces)"
Write-Host $line
