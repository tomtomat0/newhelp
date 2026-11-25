# Prints one JSON object describing this PC, for the system_info tool.
#
# Everything comes from CIM classes, the registry and cmdlet objects, never
# from parsed command output, so it works on any display language. Each
# section has its own try block: when one fails, its key is null (or an
# empty array) and "errors" names the section and the exception message.
# Targets Windows PowerShell 5.1. Dates are ISO 8601, sizes are GB with one
# decimal.
#
# Time is bounded so the caller's 60 s limit always leaves an answer: the
# sections share a budget of 40 s, measured from the start. A section that
# would start with less than a second left is skipped ("<section>: skipped:
# time budget" in errors). Every CIM query gets 10 s, but never more than
# what is left of the budget, and the Defender job waits min(8 s, what is
# left). So the sections end within about 41 s, and the whole run with
# PowerShell's own start-up well under 55 s.
$ErrorActionPreference = 'Stop'
$cimTimeout = 10
$budget = 40
$clock = [System.Diagnostics.Stopwatch]::StartNew()
$errors = New-Object System.Collections.ArrayList

function Get-Gb($bytes) { [math]::Round([double]$bytes / 1GB, 1) }
function Get-Iso($d) { if ($null -eq $d) { $null } else { ([datetime]$d).ToString('o') } }
function Add-Err($section, $e) { [void]$script:errors.Add("${section}: " + $e.Exception.Message) }

function Get-GbOrNull($bytes) { if ($null -eq $bytes) { $null } else { Get-Gb $bytes } }

# Get-Left is how many whole seconds of the budget are left.
function Get-Left { [int][math]::Floor($script:budget - $script:clock.Elapsed.TotalSeconds) }

# Test-Budget says whether section may start; if not, errors says it was skipped.
function Test-Budget($section) {
    if ((Get-Left) -ge 1) { return $true }
    [void]$script:errors.Add("${section}: skipped: time budget")
    return $false
}

# Get-Cim is Get-CimInstance with a timeout of $cimTimeout, cut to what is
# left of the budget; with nothing left it throws.
function Get-Cim([string]$ClassName, [string]$Filter) {
    $t = [math]::Min($script:cimTimeout, (Get-Left))
    if ($t -lt 1) { throw 'skipped: time budget' }
    if ($Filter) {
        Get-CimInstance -OperationTimeoutSec $t -ClassName $ClassName -Filter $Filter
    } else {
        Get-CimInstance -OperationTimeoutSec $t -ClassName $ClassName
    }
}

$o = $null
$os = $null
if (Test-Budget 'os') { try {
    $o = Get-Cim -ClassName Win32_OperatingSystem
    $cv = Get-ItemProperty -Path 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
    $display = $cv.DisplayVersion
    if (-not $display) { $display = $cv.ReleaseId }
    # Win32_OperatingSystem.Locale is a hex LCID such as "0407"; a bad one gives null.
    $locale = $null
    try { $locale = [System.Globalization.CultureInfo]::GetCultureInfo([Convert]::ToInt32([string]$o.Locale, 16)).Name } catch { $locale = $null }
    $uptime = $null
    if ($o.LastBootUpTime) { $uptime = [math]::Round(((Get-Date) - $o.LastBootUpTime).TotalHours, 1) }
    $os = [ordered]@{
        caption         = [string]$o.Caption
        version         = [string]$o.Version
        build           = [string]$cv.CurrentBuildNumber
        display_version = [string]$display
        install_date    = Get-Iso $o.InstallDate
        last_boot       = Get-Iso $o.LastBootUpTime
        uptime_hours    = $uptime
        locale          = $locale
        locale_id       = [string]$o.Locale
        ui_language     = (Get-UICulture).Name
        architecture    = [string]$o.OSArchitecture
    }
} catch { Add-Err 'os' $_ } }

$computer = $null
if (Test-Budget 'computer') { try {
    $cs = Get-Cim -ClassName Win32_ComputerSystem
    $bios = Get-Cim -ClassName Win32_BIOS
    $computer = [ordered]@{
        manufacturer = [string]$cs.Manufacturer
        model        = [string]$cs.Model
        bios_version = [string]$bios.SMBIOSBIOSVersion
        serial       = [string]$bios.SerialNumber
    }
} catch { Add-Err 'computer' $_ } }

$cpu = $null
if (Test-Budget 'cpu') { try {
    $procs = @(Get-Cim -ClassName Win32_Processor)
    $cores = 0
    $logical = 0
    foreach ($p in $procs) {
        $cores += [int]$p.NumberOfCores
        $logical += [int]$p.NumberOfLogicalProcessors
    }
    $cpu = [ordered]@{
        name    = ([string]$procs[0].Name).Trim()
        cores   = $cores
        logical = $logical
    }
} catch { Add-Err 'cpu' $_ } }

$memory = $null
if (Test-Budget 'memory') { try {
    if ($null -eq $o) { throw 'operating system query failed' }
    # These two are in KB.
    $memory = [ordered]@{
        total_gb = Get-Gb ([double]$o.TotalVisibleMemorySize * 1KB)
        free_gb  = Get-Gb ([double]$o.FreePhysicalMemory * 1KB)
    }
} catch { Add-Err 'memory' $_ } }

$disks = @()
if (Test-Budget 'disks') { try {
    $disks = @(Get-Cim -ClassName Win32_LogicalDisk -Filter 'DriveType=3' | ForEach-Object {
        [ordered]@{
            drive      = [string]$_.DeviceID
            filesystem = [string]$_.FileSystem
            size_gb    = Get-GbOrNull $_.Size
            free_gb    = Get-GbOrNull $_.FreeSpace
        }
    })
} catch { Add-Err 'disks' $_ } }

$gpus = @()
if (Test-Budget 'gpus') { try {
    $gpus = @(Get-Cim -ClassName Win32_VideoController | ForEach-Object {
        [ordered]@{ name = [string]$_.Name; driver_version = [string]$_.DriverVersion }
    })
} catch { Add-Err 'gpus' $_ } }

$network = @()
if (Test-Budget 'network') { try {
    $network = @(Get-Cim -ClassName Win32_NetworkAdapterConfiguration -Filter 'IPEnabled=TRUE' | ForEach-Object {
        $ips = @($_.IPAddress | Where-Object { $_ -match '^\d+\.\d+\.\d+\.\d+$' } | ForEach-Object { [string]$_ })
        [ordered]@{
            description = [string]$_.Description
            mac         = [string]$_.MACAddress
            ipv4        = $ips
            gateway     = @($_.DefaultIPGateway | Where-Object { $_ } | ForEach-Object { [string]$_ })
            dns         = @($_.DNSServerSearchOrder | Where-Object { $_ } | ForEach-Object { [string]$_ })
        }
    })
} catch { Add-Err 'network' $_ } }

# One Win32_PnPEntity query serves both the audio endpoints and the devices
# with a problem code.
$audio = $null
$problems = @()
if (Test-Budget 'audio and problem_devices') { try {
    $pnp = @(Get-Cim -ClassName Win32_PnPEntity -Filter "ConfigManagerErrorCode<>0 OR PNPClass='AudioEndpoint'")
    $endpoints = @($pnp | Where-Object { $_.PNPClass -eq 'AudioEndpoint' } | ForEach-Object {
        [ordered]@{ name = [string]$_.Name; status = [string]$_.Status }
    })
    $problems = @($pnp | Where-Object { [int]$_.ConfigManagerErrorCode -ne 0 } | ForEach-Object {
        [ordered]@{
            name       = [string]$_.Name
            class      = [string]$_.PNPClass
            error_code = [int]$_.ConfigManagerErrorCode
        }
    })
    $cards = @(Get-Cim -ClassName Win32_SoundDevice | ForEach-Object {
        [ordered]@{ name = [string]$_.Name; status = [string]$_.Status }
    })
    $audio = [ordered]@{ devices = $cards; endpoints = $endpoints }
} catch { Add-Err 'audio and problem_devices' $_ } }

$battery = $null
if (Test-Budget 'battery') { try {
    $b = Get-Cim -ClassName Win32_Battery | Select-Object -First 1
    if ($b) {
        # BatteryStatus is a number, so the names below do not depend on the language.
        $names = @{ 1 = 'discharging'; 2 = 'ac'; 3 = 'fully_charged'; 4 = 'low'; 5 = 'critical'; 6 = 'charging'; 7 = 'charging_high'; 8 = 'charging_low'; 9 = 'charging_critical'; 10 = 'undefined'; 11 = 'partially_charged' }
        $code = [int]$b.BatteryStatus
        $status = [string]$code
        if ($names.ContainsKey($code)) { $status = $names[$code] }
        $battery = [ordered]@{
            charge_percent = [int]$b.EstimatedChargeRemaining
            status         = $status
        }
    }
} catch { Add-Err 'battery' $_ } }

$pending = $null
if (Test-Budget 'pending_reboot') { try {
    $pending = (Test-Path 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending') -or
        (Test-Path 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\RebootRequired')
    if (-not $pending) {
        $sm = Get-ItemProperty -Path 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager' -Name PendingFileRenameOperations -ErrorAction SilentlyContinue
        if ($sm -and $sm.PendingFileRenameOperations) { $pending = $true }
    }
    $pending = [bool]$pending
} catch { Add-Err 'pending_reboot' $_ } }

# Defender can hang, so it runs as a job with a time limit (8 s, or what is
# left of the budget); it goes last.
$defender = $null
$job = $null
if (Test-Budget 'defender') { try {
    $wait = [math]::Min(8, (Get-Left))
    $job = Start-Job -ScriptBlock {
        $ErrorActionPreference = 'Stop'
        $mp = Get-MpComputerStatus
        $upd = $null
        if ($mp.AntivirusSignatureLastUpdated) { $upd = ([datetime]$mp.AntivirusSignatureLastUpdated).ToString('o') }
        @{
            antivirus_enabled      = [bool]$mp.AntivirusEnabled
            realtime_protection    = [bool]$mp.RealTimeProtectionEnabled
            signature_age_days     = [int]$mp.AntivirusSignatureAge
            signature_last_updated = $upd
        }
    }
    if (Wait-Job -Job $job -Timeout $wait) {
        $r = Receive-Job -Job $job -ErrorAction Stop
        $defender = [ordered]@{
            antivirus_enabled      = [bool]$r.antivirus_enabled
            realtime_protection    = [bool]$r.realtime_protection
            signature_age_days     = [int]$r.signature_age_days
            signature_last_updated = $r.signature_last_updated
        }
    } else {
        [void]$errors.Add("defender: no answer within $wait seconds")
    }
} catch { Add-Err 'defender' $_ } }
if ($job) {
    try { Stop-Job -Job $job -ErrorAction SilentlyContinue; Remove-Job -Job $job -Force -ErrorAction SilentlyContinue } catch { }
}

$result = [ordered]@{
    os              = $os
    computer        = $computer
    cpu             = $cpu
    memory          = $memory
    disks           = $disks
    gpus            = $gpus
    network         = $network
    audio           = $audio
    problem_devices = $problems
    battery         = $battery
    pending_reboot  = $pending
    defender        = $defender
    errors          = @($errors | ForEach-Object { [string]$_ })
}
# -InputObject keeps one-element arrays as arrays; piping would unwrap them.
ConvertTo-Json -InputObject $result -Depth 5 -Compress
