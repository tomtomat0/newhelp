# Renders the screenshots of every window state in light, dark and high
# contrast at 96 and 192 DPI into docs\superpowers\ui-screenshots\.
# Run from the repo root in Windows PowerShell 5.1:
#   .\scripts\shots.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$dir = Join-Path $root 'docs\superpowers\ui-screenshots'
New-Item -ItemType Directory -Force -Path $dir | Out-Null
Get-ChildItem -LiteralPath $dir -Filter *.png -File | Remove-Item -Force

$old = $env:NH_SHOTS_DIR
$env:NH_SHOTS_DIR = $dir
Push-Location $root
try {
    go test -tags uishots -p 1 -count=1 -run TestShots ./internal/helper ./internal/agent ./internal/supporter
    if ($LASTEXITCODE -ne 0) { throw "go test failed with exit code $LASTEXITCODE" }
} finally {
    Pop-Location
    if ($null -eq $old) { Remove-Item Env:NH_SHOTS_DIR -ErrorAction SilentlyContinue } else { $env:NH_SHOTS_DIR = $old }
}
(Get-ChildItem -LiteralPath $dir -Filter *.png).Count.ToString() + ' screenshots in ' + $dir
