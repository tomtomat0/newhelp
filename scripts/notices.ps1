# Writes THIRD_PARTY_NOTICES.txt: the licences of the Rust standard library, of
# musl (the C library inside the Linux programs) and of every crate built into
# the programs for Windows or Linux. Run it from the repo root whenever
# Cargo.lock or the Rust version changes; the file goes with every release.
# Works in Windows PowerShell 5.1 and in PowerShell 7 on any system, with the
# same result: on Linux pwsh -File scripts/notices.ps1.
$ErrorActionPreference = 'Stop'
if (-not (Test-Path 'Cargo.lock')) { throw 'Run this script from the repo root (Cargo.lock not found).' }

[Console]::OutputEncoding = New-Object Text.UTF8Encoding $false # what cargo writes
function Get-Metadata($target) {
    # Windows PowerShell takes a program's messages for errors, even if thrown away.
    $ErrorActionPreference = 'Continue'
    $json = & cargo metadata --format-version 1 --locked --filter-platform $target 2>$null
    if ($LASTEXITCODE -ne 0) { throw "cargo metadata failed for $target (exit $LASTEXITCODE)." }
    return ($json -join "`n") | ConvertFrom-Json
}

# The crates reachable through normal dependencies (not build or test ones)
# from the programs handed out, which are the same ones on both systems.
$roots = 'helper', 'supporter', 'nh-relay'
$crates = @{}
foreach ($target in 'x86_64-pc-windows-msvc', 'x86_64-unknown-linux-musl') {
    $meta = Get-Metadata $target
    $packages = @{}; foreach ($p in $meta.packages) { $packages[$p.id] = $p }
    $nodes = @{}; foreach ($n in $meta.resolve.nodes) { $nodes[$n.id] = $n }
    $queue = New-Object Collections.Queue
    foreach ($p in $meta.packages) { if (-not $p.source -and $roots -contains $p.name) { $queue.Enqueue($p.id) } }
    if ($queue.Count -ne $roots.Count) { throw "Not all of $($roots -join ', ') found in the workspace." }
    $seen = @{}
    while ($queue.Count) {
        $id = $queue.Dequeue()
        if ($seen[$id]) { continue }
        $seen[$id] = $true
        if ($packages[$id].source) { $crates["$($packages[$id].name) $($packages[$id].version)"] = $packages[$id] }
        foreach ($d in $nodes[$id].deps) {
            if ($d.dep_kinds | Where-Object { $null -eq $_.kind }) { $queue.Enqueue($d.pkg) }
        }
    }
}

# Many crates share a licence text: each text once, with the crates it is for.
$texts = @{}
function Add-Text($crate, $text) {
    $text = ($text -replace "`r`n?", "`n").Trim()
    if (-not $texts.ContainsKey($text)) { $texts[$text] = New-Object Collections.Generic.List[string] }
    if (-not $texts[$text].Contains($crate)) { $texts[$text].Add($crate) }
}
$doc = Join-Path (& rustc --print sysroot) 'share/doc/rust'
$std = [IO.File]::ReadAllText((Join-Path $doc 'COPYRIGHT-library.html'))
$std = [Net.WebUtility]::HtmlDecode(($std -replace '(?s)<(style|script|title)\b.*?</\1>', '' -replace '<[^>]+>', ''))
Add-Text 'the Rust standard library and the crates it contains' ($std -replace '[ \t]+(?=\r?\n)', '' -replace '(\r?\n){3,}', "`n`n")
# Rust brings the musl it links into the Linux programs, but not its licence.
$musl = [IO.File]::ReadAllText((Join-Path (Get-Location) 'scripts/licences/musl.txt'))
Add-Text 'musl, the C library in the programs for Linux (MIT)' $musl
$mit = [IO.File]::ReadAllText((Join-Path $doc 'licenses/MIT.txt'))
foreach ($key in $crates.Keys) {
    $p = $crates[$key]
    $title = "$key ($($p.license))"
    $files = @(Get-ChildItem -LiteralPath (Split-Path $p.manifest_path) -File |
            Where-Object { $_.Name -match '^(LICEN[CS]E|NOTICE|COPYING|COPYRIGHT|UNLICENSE)' })
    foreach ($f in $files) { Add-Text $title ([IO.File]::ReadAllText($f.FullName)) }
    if (-not $files) {
        # Some crates name their licence only in Cargo.toml.
        if ($p.license -notmatch 'MIT') { throw "No licence file for $key ($($p.license))." }
        $authors = if ($p.authors) { @($p.authors) -join ', ' } else { "The $($p.name) authors" }
        Add-Text $title $mit.Replace('<year> <copyright holders>', $authors)
    }
}

$blocks = New-Object Collections.Generic.List[string]
$line = '=' * 78
foreach ($text in $texts.Keys) {
    $names = [string[]]$texts[$text].ToArray()
    [Array]::Sort($names, [StringComparer]::Ordinal)
    $blocks.Add("$line`n" + ($names -join "`n") + "`n$line`n`n$text`n`n")
}
$sorted = $blocks.ToArray()
[Array]::Sort($sorted, [StringComparer]::Ordinal)
$head = "NewHelp contains the following third-party software. Each part is under its`nown licence, reproduced below; these licences are not changed by NewHelp's own.`n`n"
$path = Join-Path (Get-Location) 'THIRD_PARTY_NOTICES.txt'
[IO.File]::WriteAllText($path, $head + ($sorted -join ''), (New-Object Text.UTF8Encoding $false))
Write-Host "Wrote THIRD_PARTY_NOTICES.txt ($($crates.Count) crates, the Rust standard library and musl)."
