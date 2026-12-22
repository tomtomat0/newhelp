# TEMPORARY: an installed Go version (from main, 1.0.0) updates itself to this build (1.0.1).
$ErrorActionPreference = 'Stop'
$root = (Get-Location).Path
$text = [IO.File]::ReadAllText("$root\scripts\smoke.ps1")
$lib = $text.Substring(0, $text.IndexOf('$oneTimeRule =')) -replace '(?s)^.*?\)\r?\n\$ErrorActionPreference', '$ErrorActionPreference'
$Force = $true; $Bin = "$root\old\bin"; $Shots = "$root\bin\smoke"
. ([scriptblock]::Create($lib))
function Client($path) { $script:Bin = $path; Start-Supporter }
function Stop-Client { $script:mcp.StandardInput.Close(); $null = $script:mcp.WaitForExit(10000); $script:reading = $null }
$relay = $null
try {
    Step 'Relay (new) and account'
    New-Item -ItemType Directory -Force "$root\r\updates" | Out-Null
    $token = (& "$root\bin\relay.exe" adduser --db "$root\r\accounts.json" --name Tom | Select-Object -Last 1).Trim()
    $relay = Start-Process "$root\bin\relay.exe" "serve --db $root\r\accounts.json --listen 127.0.0.1:8080 --updates $root\r\updates" -PassThru -NoNewWindow
    Start-Sleep 1
    & "$root\old\bin\supporter.exe" init --relay ws://127.0.0.1:8080 --token $token
    Step 'Old helper, old supporter: permanent access'
    $h = Start-Process "$root\old\bin\helper.exe" '--lang en' -PassThru
    Click '^Get help now'
    $code = (Wait-Element '^\d{4}\s\d{4}$').Current.Name -replace '\D', ''
    Client "$root\old\bin"
    Call 'connect' @{ code = $code }
    Click 'Yes$'
    Click '^Allow$'
    Assert ((Answer) -match 'Helper version 1.0.0') 'old session'
    Call 'request_permanent_access' @{ session = 's1'; pc_name = 'Old PC'; note = 'n' }
    Click 'Yes$'
    Click '^Allow$'
    Assert ((Answer 180) -notmatch '^ERROR') 'old permanent access'
    $null = Tool 'end_session' @{ session = 's1' }
    $h.CloseMainWindow() | Out-Null; $null = $h.WaitForExit(10000); if (-not $h.HasExited) { $h.Kill() }
    Get-ChildItem "$env:ProgramData\NewHelp" | Out-Host
    Step 'The update'
    Copy-Item "$root\bin\release\helper.exe" "$root\r\updates"
    Copy-Item "$root\bin\release\manifest.json" "$root\r\updates"
    Restart-Service NewHelp
    $end = (Get-Date).AddMinutes(8)
    while ((Get-Date) -lt $end -and (Get-FileHash "$installed\helper.exe").Hash -ne (Get-FileHash "$root\bin\release\helper.exe").Hash) { Start-Sleep 5 }
    Assert ((Get-FileHash "$installed\helper.exe").Hash -eq (Get-FileHash "$root\bin\release\helper.exe").Hash) 'the new program is in place'
    Start-Sleep 150 # past the watchdog's check
    Assert ((Get-FileHash "$installed\helper.exe").Hash -eq (Get-FileHash "$root\bin\release\helper.exe").Hash) 'and stays'
    Assert ((Get-Service NewHelp).Status -eq 'Running') 'the service runs'
    Get-ChildItem $installed, "$env:ProgramData\NewHelp" | Out-Host
    Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\NewHelp' | Out-Host
    Get-NetFirewallRule -DisplayName 'NewHelp*' | Select-Object DisplayName, Direction, Action | Out-Host
    Step 'Old supporter, updated helper'
    Call 'connect' @{ code = 'Old PC' }
    Click 'Yes$'
    Assert ((Answer) -match 'Helper version 1.0.1') 'the old supporter connects'
    $null = Tool 'run_powershell' @{ session = 's2'; script = 'Get-Date' }
    $null = Tool 'end_session' @{ session = 's2' }
    Stop-Client
    Step 'New supporter with the old settings and key'
    Client "$root\bin"
    Assert ((Tool 'list_devices') -match 'Old PC.*online') 'the PC list is read'
    Call 'connect' @{ code = 'Old PC' }
    Click '^Yes$'
    Assert ((Answer) -match 'Helper version 1.0.1') 'the new supporter connects'
    Assert ((Tool 'run_powershell' @{ session = 's1'; script = 'Get-Service winmgmt | Select-Object Name, Status' }) -match 'Running') 'scripts run'
    $null = Tool 'end_session' @{ session = 's1' }
    Stop-Client
    Step 'and in the network alone, without the relay'
    $relay.Kill(); Start-Sleep 5
    Client "$root\bin"
    Call 'connect' @{ code = 'Old PC' }
    Click '^Yes$' 60
    Assert ((Answer) -match 'Connected as') 'connected through the local network'
    $null = Tool 'end_session' @{ session = 's1' }
    Step 'Turning off by the old shortcut'
    $lnk = Get-ChildItem "$env:ProgramData\Microsoft\Windows\Start Menu\Programs" -Recurse -Filter 'NewHelp*.lnk'
    $lnk | Out-Host
    $sh = New-Object -ComObject WScript.Shell
    foreach ($l in $lnk) { $c = $sh.CreateShortcut($l.FullName); Write-Host "    $($c.TargetPath) $($c.Arguments)" }
    Start-Process ($lnk | Where-Object Name -match 'access|beenden').FullName
    Click '^Yes$'
    Click '^OK$'
    Start-Sleep 5
    Assert (-not (Get-Service NewHelp -ErrorAction SilentlyContinue)) 'the service is gone'
    Step 'Uninstall as Windows does'
    $u = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\NewHelp').UninstallString
    Write-Host "    $u"
    Start-Process cmd.exe "/c `"$u`""
    Click '^(OK|Close)$'
    Start-Sleep 5
    Assert (-not (Test-Path "$installed\helper.exe")) 'the program is gone'
    Get-Content "$env:ProgramData\NewHelp\activity.log" -Encoding UTF8 | Out-Host
    Write-Host 'UPGRADE GOOD'
} catch {
    Write-Host $_ -ForegroundColor Red; Write-Host $_.ScriptStackTrace
    Save-Screen 'failed'
    $b = [Drawing.Image]::FromFile((Join-Path $Shots 'failed.png')); $small = New-Object Drawing.Bitmap $b, 1280, 720
    $ms = New-Object IO.MemoryStream; $small.Save($ms, [Drawing.Imaging.ImageFormat]::Jpeg)
    $e64 = [Convert]::ToBase64String($ms.ToArray()); for ($i = 0; $i -lt $e64.Length; $i += 4000) { Write-Host ('JPG:' + $e64.Substring($i, [math]::Min(4000, $e64.Length - $i))) }
    Get-ChildItem $installed, "$env:ProgramData\NewHelp" -ErrorAction SilentlyContinue | Out-Host
    foreach ($l in "$env:ProgramData\NewHelp\activity.log", "$env:ProgramData\NewHelp\update.json") { if (Test-Path $l) { Write-Host "--- $l"; Get-Content $l -Encoding UTF8 | Select-Object -Last 30 | Out-Host } }
    try { Get-EventLog -LogName Application -Source NewHelp -Newest 20 | Format-List TimeGenerated, Message | Out-Host } catch { Write-Host "no events: $_" }
    throw
} finally { if ($relay -and -not $relay.HasExited) { $relay.Kill() } }
