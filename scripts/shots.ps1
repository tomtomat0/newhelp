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
    # One after the other: they set the look and the scaling for the whole process.
    cargo test --locked -p helper -p supporter --lib shots -- --ignored --test-threads=1
    if ($LASTEXITCODE -ne 0) { throw "cargo test failed with exit code $LASTEXITCODE" }
} finally {
    Pop-Location
    if ($null -eq $old) { Remove-Item Env:NH_SHOTS_DIR -ErrorAction SilentlyContinue } else { $env:NH_SHOTS_DIR = $old }
}
(Get-ChildItem -LiteralPath $dir -Filter *.png).Count.ToString() + ' screenshots in ' + $dir
