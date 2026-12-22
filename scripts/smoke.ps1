# Runs the built programs against each other on this PC, as people would use
# them: a one-time session in the local network with no relay and no setup,
# permanent access, the Windows service, and the uninstall. It clicks the
# buttons itself.
#
# It INSTALLS AND REMOVES NewHelp on this PC and uses %APPDATA%\NewHelp: only
# for a test PC. CI runs it. In Windows PowerShell 5.1 as administrator:
#   .\scripts\build.ps1; .\scripts\smoke.ps1 -Force
# With -Container IMAGE (Docker for Windows containers, an image with this PC's
# version of Windows) it only checks helping and being helped between this PC
# and one with a network address of its own, through this PC's firewall.
param([switch]$Force, [string]$Container, [string]$Bin = 'bin', [string]$Shots = 'bin\smoke')
$ErrorActionPreference = 'Stop'
if (-not $Force) { throw 'This installs and removes NewHelp on this PC. Add -Force on a test PC.' }
$installed = Join-Path $env:ProgramFiles 'NewHelp'
if ((Test-Path $installed) -or (Test-Path "$env:APPDATA\NewHelp")) { throw 'NewHelp is in use on this PC: not a test PC.' }
$Bin = (Resolve-Path $Bin).Path
New-Item -ItemType Directory -Force $Shots | Out-Null
$Shots = (Resolve-Path $Shots).Path
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, WindowsBase, System.Windows.Forms, System.Drawing
Add-Type -Namespace Smoke -Name User32 -MemberDefinition @'
[DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint x, uint y, uint data, UIntPtr info);
[DllImport("user32.dll")] public static extern IntPtr GetAncestor(IntPtr window, uint flags);
[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int cx, int cy, uint flags);
'@

function Step($text) { Write-Host "==> $text" -ForegroundColor Cyan }
function Assert($ok, $text) { if (-not $ok) { throw "FAILED: $text" }; Write-Host "    ok: $text" }

function Save-Screen($name) {
    $b = [Windows.Forms.Screen]::PrimaryScreen.Bounds
    $bmp = New-Object Drawing.Bitmap $b.Width, $b.Height
    $g = [Drawing.Graphics]::FromImage($bmp)
    try { $g.CopyFromScreen(0, 0, 0, 0, $bmp.Size); $bmp.Save((Join-Path $Shots "$name.png")) } catch { Write-Host "    no picture: $_" }
    $g.Dispose(); $bmp.Dispose()
}

# --- Windows on the screen

$uia = [Windows.Automation.AutomationElement]
function Get-Elements {
    $pids = @(Get-Process helper, NewHelp, supporter, 'uninstall-*' -ErrorAction SilentlyContinue | ForEach-Object Id)
    foreach ($w in $uia::RootElement.FindAll('Children', [Windows.Automation.Condition]::TrueCondition)) {
        try {
            if ($pids -contains $w.Current.ProcessId) {
                $w
                $w.FindAll('Descendants', [Windows.Automation.Condition]::TrueCondition)
            }
        } catch { } # gone meanwhile
    }
}
# The first element whose name matches.
function Wait-Element($pattern, $seconds = 30, [switch]$Button) {
    $end = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $end) {
        foreach ($e in Get-Elements) {
            try {
                if ($e.Current.Name -match $pattern -and -not $e.Current.IsOffscreen -and
                    (-not $Button -or ($e.Current.IsEnabled -and $e.Current.ClassName -eq 'Button'))) { return $e }
            } catch { }
        }
        Start-Sleep -Milliseconds 300
    }
    Save-Screen 'failed'
    $names = Get-Elements | ForEach-Object { try { "$($_.Current.ClassName) '$($_.Current.Name)' enabled=$($_.Current.IsEnabled)" } catch { } }
    throw "No '$pattern' on the screen after $seconds s. There is:`n$($names -join "`n")"
}
function Click($pattern, $seconds = 30) {
    $e = Wait-Element $pattern $seconds -Button
    Save-Screen ('{0:d2}-{1}' -f ++$script:shot, ($pattern -replace '\W+', ''))
    $name = $e.Current.Name
    # Both sides' windows are on this screen: this one in front of all others.
    $w = [Smoke.User32]::GetAncestor([IntPtr]$e.Current.NativeWindowHandle, 2)
    foreach ($after in -1, -2) { $null = [Smoke.User32]::SetWindowPos($w, [IntPtr]$after, 0, 0, 0, 0, 0x13) }
    $r = $e.Current.BoundingRectangle
    [Windows.Forms.Cursor]::Position = New-Object Drawing.Point ([int]($r.X + $r.Width / 2)), ([int]($r.Y + $r.Height / 2))
    Start-Sleep -Milliseconds 100
    [Smoke.User32]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero) # left button down, up
    [Smoke.User32]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 300
    Write-Host "    clicked: $name"
}

# --- The MCP server

function Start-Supporter {
    $i = New-Object Diagnostics.ProcessStartInfo "$Bin\supporter.exe", 'mcp'
    $i.UseShellExecute = $false
    $i.RedirectStandardInput = $i.RedirectStandardOutput = $true
    $i.StandardOutputEncoding = New-Object Text.UTF8Encoding $false
    [Console]::InputEncoding = New-Object Text.UTF8Encoding $false # for its input, without a mark at the start
    $script:mcp = [Diagnostics.Process]::Start($i)
    $script:id = 0
    Send 'initialize' @{ protocolVersion = '2025-06-18'; capabilities = @{}; clientInfo = @{ name = 'smoke'; version = '1' } }
    $null = Receive
    $script:mcp.StandardInput.WriteLine('{"jsonrpc":"2.0","method":"notifications/initialized"}')
}
function Send($method, $params) {
    $script:id++
    $script:mcp.StandardInput.WriteLine((@{ jsonrpc = '2.0'; id = $script:id; method = $method; params = $params } | ConvertTo-Json -Depth 9 -Compress))
    $script:mcp.StandardInput.Flush()
}
function Receive($seconds = 90) {
    $end = (Get-Date).AddSeconds($seconds)
    while ($true) {
        if (-not $script:reading) { $script:reading = $script:mcp.StandardOutput.ReadLineAsync() }
        if (-not $script:reading.Wait([math]::Max(1, ($end - (Get-Date)).TotalMilliseconds))) { Save-Screen 'failed'; throw "No answer from supporter.exe in $seconds s." }
        $line = $script:reading.Result; $script:reading = $null
        if ($null -eq $line) { throw 'supporter.exe ended.' }
        $m = $line | ConvertFrom-Json
        if ($m.id -eq $script:id) { return $m }
    }
}
function Call($tool, $arguments = @{}) { Send 'tools/call' @{ name = $tool; arguments = $arguments } }
# The answer to the last call, as text; an error starts with "ERROR: ".
function Answer($seconds = 90) {
    $m = Receive $seconds
    if ($m.error) { return "ERROR: $($m.error.message)" }
    $t = @($m.result.content | ForEach-Object { if ($_.text) { $_.text } else { "<$($_.type) $($_.mimeType) $($_.data.Length)>" } }) -join "`n"
    if ($m.result.isError) { $t = "ERROR: $t" }
    Write-Host ('    answer: ' + ($t -replace '\s+', ' ').Substring(0, [math]::Min(300, ($t -replace '\s+', ' ').Length)))
    return $t
}
function Tool($tool, $arguments = @{}) { Call $tool $arguments; Answer }

$oneTimeRule = 'NewHelp (one-time help)*'
$lanRule = 'NewHelp (local network)'
function Get-Rule($name) { @(Get-NetFirewallRule -DisplayName $name -ErrorAction SilentlyContinue) }

try {
    if ($Container) {
        Step 'A supporter on another host in the network'
        # Pulled before a code waits.
        & docker pull --quiet $Container
        $docker = 'run', '--rm', '-i', '-v', "${Bin}:C:\nh:ro", $Container, 'C:\nh\supporter.exe'
        $helper = Start-Process "$Bin\NewHelp.exe" '--lang en' -PassThru
        Click '^Get help now'
        $code = (Wait-Element '^\d{4}\s\d{4}$').Current.Name -replace '\D', ''
        $list = (& docker @docker nearby) -join "`n"
        Write-Host "    answer: $list"
        Assert ($list -match $code.Substring(0, 4)) 'the PC is found from there'
        # In the container nobody can answer the supporter's own question, so it
        # stops there: with the code proved, as the helper gives up after 10 s
        # otherwise.
        $shell = Start-Process docker (($docker + 'shell', $code) -join ' ') -PassThru -NoNewWindow
        $from = { @(Get-NetTCPConnection -OwningProcess $helper.Id -State Established -ErrorAction SilentlyContinue |
            Where-Object { $_.RemoteAddress -ne $_.LocalAddress -and $_.RemoteAddress -ne '127.0.0.1' }) }
        foreach ($n in 1..60) { if (& $from) { break }; Start-Sleep 1 }
        Start-Sleep 15
        Assert (& $from) 'the supporter there gets in with the code'
        & docker ps -q | ForEach-Object { $null = & docker kill $_ }
        $null = $shell.WaitForExit(15000)
        Stop-Process $helper

        Step 'Helping a PC on another host in the network'
        #DBG
        & docker run --rm -v "${Bin}:C:\nh:ro" $Container powershell -c 'foreach ($d in ''comctl32'',''dwmapi'',''uxtheme'',''gdi32'',''user32'',''shell32'',''ole32'',''oleaut32'',''crypt32'',''wtsapi32'',''msimg32'',''gdiplus'',''imm32'',''usp10'',''dxgi'',''d3d11'',''userenv'',''netapi32'',''propsys'',''uiautomationcore'',''oleacc'',''shlwapi'',''winhttp'',''secur32'',''bcryptprimitives'',''iphlpapi'',''shcore'') { if (-not (Test-Path C:\Windows\System32\$d.dll)) { ''missing: '' + $d } }; $p = Start-Process C:\nh\NewHelp.exe ''--version'' -PassThru -Wait; ''exit {0:x}'' -f $p.ExitCode;  $p = Start-Process C:\nh\NewHelp.exe ''--console --no-admin --lang en'' -PassThru -RedirectStandardOutput C:\o.txt -RedirectStandardError C:\e.txt; Start-Sleep 8; $p | Out-Host; ''exit {0:x}'' -f $p.ExitCode; gc C:\o.txt, C:\e.txt; Get-WinEvent -LogName Application -MaxEvents 5 | fl Message' 2>&1 | Out-Host
        #/DBG
        $i = New-Object Diagnostics.ProcessStartInfo 'docker', "run --rm -i -v ${Bin}:C:\nh:ro $Container C:\nh\NewHelp.exe --console --no-admin --lang en"
        $i.UseShellExecute = $false
        $i.RedirectStandardInput = $i.RedirectStandardOutput = $true
        $there = [Diagnostics.Process]::Start($i)
        $code = ''
        while (-not $code) {
            $line = $there.StandardOutput.ReadLineAsync()
            if (-not $line.Wait(90000) -or $null -eq $line.Result) { throw 'The helper in the container shows no code.' }
            Write-Host "    there: $($line.Result)"
            if ($line.Result -match '^\s*(\d{4}) (\d{4})\s*$') { $code = $Matches[1] + $Matches[2] }
        }
        Start-Supporter
        Assert ((Tool 'list_nearby') -match $code.Substring(0, 4)) 'the PC there is found'
        Call 'connect' @{ code = $code }
        Click '^Yes$'
        $there.StandardInput.WriteLine('y')
        Assert ((Answer) -match 'Connected as (s\d+)') 'connected'
        $session = $Matches[1]
        Assert ((Tool 'run_powershell' @{ session = $session; script = 'Get-Service winmgmt'; note = 'Look at a service' }) -match 'winmgmt') 'a script runs there'
        $null = Tool 'end_session' @{ session = $session }
        Write-Host 'All good.' -ForegroundColor Green
        return
    }

    Step 'One-time help in the local network, with no relay and no setup'
    $helper = Start-Process "$Bin\NewHelp.exe" '--lang en' -PassThru
    Click '^Get help now'
    $code = (Wait-Element '^\d{4}\s\d{4}$').Current.Name -replace '\D', ''
    Assert (Get-Rule $oneTimeRule) 'the firewall lets supporters in'
    Start-Supporter
    Assert ((Tool 'list_nearby') -match $code.Substring(0, 4)) 'the PC is found'
    Call 'connect' @{ code = $code }
    Click '^Yes$' # Supervised
    Click '^Allow$'
    $s = Answer
    Assert ($s -match 'Connected as (s\d+)') 'connected'
    $session = $Matches[1]

    Step 'Tools'
    Assert ((Tool 'run_powershell' @{ session = $session; script = 'Get-Service winmgmt | Select-Object Name, Status'; note = 'Look at a service' }) -match 'Winmgmt\s+Running') 'a read-only script runs without asking'
    $file = "$env:PUBLIC\newhelp-smoke.txt"
    Call 'run_powershell' @{ session = $session; script = "Set-Content -Encoding UTF8 -Path '$file' -Value ('Gr' + [char]252 + 'n ' + [Environment]::UserName); Get-Content -Encoding UTF8 '$file'"; note = 'Write a test file' }
    Click '^Approve$'
    Assert ((Answer) -match "Gr$([char]252)n $env:USERNAME") 'an approved change runs'
    Call 'write_file' @{ session = $session; path = $file; content = 'written'; note = 'Write a test file' }
    Click '^Decline$'
    Assert ((Answer) -match '^ERROR: .*declined') 'a declined change does not run'
    Assert ((Tool 'read_file' @{ session = $session; path = $file }) -match "Gr$([char]252)n") 'the file is as before'
    Assert ((Tool 'system_info' @{ session = $session }) -match '"windows"|Windows') 'system information'
    Assert ((Tool 'screenshot' @{ session = $session }) -match '^ERROR: Screen view is off') 'no screenshot without consent'
    Call 'request_screen_view' @{ session = $session; note = 'See the error message' }
    Click '^Allow$'
    $null = Answer
    Assert ((Tool 'screenshot' @{ session = $session }) -match '<image image/jpeg') 'a screenshot with consent'

    Step 'Permanent access, without a relay'
    Call 'request_permanent_access' @{ session = $session; pc_name = 'Smoke PC'; note = 'Help while you are away' }
    Click '^Yes$'
    Click '^Allow$'
    $s = Answer 180
    Assert ($s -notmatch '^ERROR') 'permanent access is set up'
    Assert ((Get-Service NewHelp).Status -eq 'Running') 'the service runs'
    $rules = Get-Rule $lanRule
    Assert ($rules.Count -eq 2) 'the installed program has its firewall rule'
    $null = Tool 'end_session' @{ session = $session }
    Click '^Close$|^OK$' 10
    if (-not $helper.WaitForExit(15000)) { Write-Host '    (the window is still open)'; $helper.CloseMainWindow() | Out-Null; $null = $helper.WaitForExit(15000) }
    Start-Sleep 2
    Assert (-not (Get-Rule $oneTimeRule)) 'the one-time firewall rule is gone'

    Step 'Connecting with nobody at the PC'
    Assert ((Tool 'list_devices') -match 'Smoke PC') 'the PC is listed'
    Call 'connect' @{ code = 'Smoke PC' }
    Click '^Yes$'
    $s = Answer
    Assert ($s -match 'Connected as (s\d+)') 'connected by name'
    $session = $Matches[1]
    Call 'run_powershell' @{ session = $session; script = '[Security.Principal.WindowsIdentity]::GetCurrent().User.Value'; note = 'Who runs this' }
    Click '^Approve$'
    Assert ((Answer) -match 'S-1-5-18') 'scripts run in the service, as SYSTEM'
    Assert ((Tool 'screenshot' @{ session = $session }) -match '^ERROR: Screen view is off') 'no screenshot without consent'
    Call 'request_screen_view' @{ session = $session; note = 'See the error message' }
    Click '^Allow$'
    $null = Answer
    Assert ((Tool 'screenshot' @{ session = $session }) -match '<image image/jpeg') 'a screenshot by the part in the user''s session'
    $null = Wait-Element 'is connected'
    Assert $true 'the banner is on the screen'
    Assert (-not (Compare-Object $rules.Name (Get-Rule $lanRule).Name)) 'the service left the firewall rule alone'
    $null = Tool 'end_session' @{ session = $session }

    Step 'Turning permanent access off, as a user would'
    $off = Start-Process "$installed\helper.exe" 'agent --turn-off --lang en' -PassThru
    Click '^Yes$'
    $null = Wait-Element 'Permanent access is off'
    Click '^OK$'
    $null = $off.WaitForExit(15000)
    Start-Sleep 3
    Assert (-not (Get-Service NewHelp -ErrorAction SilentlyContinue)) 'the service is gone'
    Assert (Test-Path "$installed\helper.exe") 'the program stays'

    Step 'Uninstalling'
    $un = Start-Process "$installed\helper.exe" 'uninstall --lang en' -PassThru
    $null = Wait-Element 'removed'
    Click '^(OK|Close)$'
    Start-Sleep 5
    Assert (-not (Test-Path "$installed\helper.exe")) 'the program is gone'
    Assert (-not (Get-Rule $lanRule)) 'the firewall rule is gone'
    Assert (-not (Test-Path 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\NewHelp')) 'the Apps entry is gone'
    $log = "$env:ProgramData\NewHelp\activity.log"
    Assert (Test-Path $log) 'the activity log stays'
    Get-Content $log -Encoding UTF8 | ForEach-Object { Write-Host "    log: $_" }
    Write-Host 'All good.' -ForegroundColor Green
} catch {
    Write-Host $_ -ForegroundColor Red
    Write-Host $_.ScriptStackTrace
    Save-Screen 'failed'
    #DBG
    Get-Content "$Shots\out.txt", "$Shots\err.txt" -ErrorAction SilentlyContinue | ForEach-Object { Write-Host "OUT: $_" }; $shell | Out-Host
    $b = [Drawing.Image]::FromFile((Join-Path $Shots 'failed.png')); $small = New-Object Drawing.Bitmap $b, 1280, 720
    $ms = New-Object IO.MemoryStream; $small.Save($ms, [Drawing.Imaging.ImageFormat]::Jpeg)
    $e64 = [Convert]::ToBase64String($ms.ToArray()); for ($i = 0; $i -lt $e64.Length; $i += 4000) { Write-Host ('JPG:' + $e64.Substring($i, [math]::Min(4000, $e64.Length - $i))) }
    #/DBG
    foreach ($l in "$env:ProgramData\NewHelp\activity.log", "$env:APPDATA\NewHelp\audit.log") {
        if (Test-Path $l) { Write-Host "--- $l"; Get-Content $l -Encoding UTF8 | Select-Object -Last 30 }
    }
    try { Get-EventLog -LogName Application -Source NewHelp -Newest 20 | Format-List TimeGenerated, Message | Out-Host } catch { Write-Host "no events: $_" }
    throw
} finally {
    if ($script:mcp -and -not $script:mcp.HasExited) { $script:mcp.StandardInput.Close(); if (-not $script:mcp.WaitForExit(10000)) { $script:mcp.Kill() } }
}
