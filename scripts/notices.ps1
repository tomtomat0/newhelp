# Writes THIRD_PARTY_NOTICES.txt: the licences of Go and of every module built
# into the programs in bin\. Run it from the repo root after scripts\build.ps1
# whenever go.mod or the Go version changes; the file goes with every release.
$ErrorActionPreference = 'Stop'
if (-not (Get-Command go -ErrorAction SilentlyContinue)) {
    $env:Path = "C:\Program Files\Go\bin;$env:Path"
}

$mods = @{}
foreach ($bin in 'bin\helper.exe', 'bin\supporter.exe', 'bin\relay.exe', 'bin\relay-linux-amd64') {
    $info = & go version -m $bin
    if ($LASTEXITCODE -ne 0) { throw "go version -m $bin failed: run scripts\build.ps1 first." }
    foreach ($line in $info) {
        $f = $line.Trim() -split "`t"
        if ($f[0] -eq 'dep') { $mods[$f[1]] = $f[2] }
    }
}
if ($mods.Count -eq 0) { throw 'No modules found in bin\.' }

$out = New-Object Text.StringBuilder
function Add-Notice($title, $dir) {
    $files = @(Get-ChildItem -LiteralPath $dir -File | Where-Object { $_.Name -match '^(LICEN[CS]E|NOTICE|COPYING|PATENTS)' } | Sort-Object Name)
    if (-not ($files | Where-Object { $_.Name -match '^(LICEN[CS]E|COPYING)' })) { throw "No licence file for $title in $dir." }
    foreach ($file in $files) {
        $text = [IO.File]::ReadAllText($file.FullName) -replace "`r`n", "`n"
        [void]$out.Append(('=' * 78) + "`n$title ($($file.Name))`n" + ('=' * 78) + "`n`n" + $text.Trim() + "`n`n")
    }
}

[void]$out.Append("RemoteHelp contains the following third-party software. Each part is under its`nown licence, reproduced below; these licences are not changed by RemoteHelp's own.`n`n")
Add-Notice 'Go standard library and runtime' (& go env GOROOT)
foreach ($m in $mods.Keys | Sort-Object) {
    $dir = & go list -m -f '{{.Dir}}' $m
    if ($LASTEXITCODE -ne 0 -or -not $dir) { throw "go list -m $m failed." }
    Add-Notice "$m $($mods[$m])" $dir
}
$path = Join-Path (Get-Location) 'THIRD_PARTY_NOTICES.txt'
[IO.File]::WriteAllText($path, $out.ToString(), (New-Object Text.UTF8Encoding $false))
Write-Host "Wrote THIRD_PARTY_NOTICES.txt ($($mods.Count) modules and Go)."
