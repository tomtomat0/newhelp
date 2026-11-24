# Prints one JSON object describing this PC, for the system_info tool.
#
# Everything comes from CIM classes, the registry and cmdlet objects, never
# from parsed command output, so it works on any display language. Each
# section has its own try block: when one fails, its key is null (or an
# empty array) and "errors" names the section and the exception message.
# Targets Windows PowerShell 5.1. Dates are ISO 8601, sizes are GB with one
# decimal.
#
# Time is bounded so the caller's 60 s limit always leaves an answer: every
# CIM query gets 4 s (10 queries, 40 s at worst) and the Defender job 8 s,
# so the worst case is about 48 s plus PowerShell's own start-up.
$ErrorActionPreference = 'Stop'
$cimTimeout = 4
$errors = New-Object System.Collections.ArrayList

function Get-Gb($bytes) { [math]::Round([double]$bytes / 1GB, 1) }
function Get-Iso($d) { if ($null -eq $d) { $null } else { ([datetime]$d).ToString('o') } }
function Add-Err($section, $e) { [void]$script:errors.Add("${section}: " + $e.Exception.Message) }

function Get-GbOrNull($bytes) { if ($null -eq $bytes) { $null } else { Get-Gb $bytes } }

$o = $null
$os = $null
try {
    $o = Get-CimInstance -OperationTimeoutSec $cimTimeout -ClassName Win32_OperatingSystem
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
} catch { Add-Err 'os' $_ }

$computer = $null
try {
    $cs = Get-CimInstance -OperationTimeoutSec $cimTimeout -ClassName Win32_ComputerSystem
    $bios = Get-CimInstance -OperationTimeoutSec $cimTimeout -ClassName Win32_BIOS
    $computer = [ordered]@{
        manufacturer = [string]$cs.Manufacturer
        model        = [string]$cs.Model
        bios_version = [string]$bios.SMBIOSBIOSVersion
        serial       = [string]$bios.SerialNumber
    }
} catch { Add-Err 'computer' $_ }

$cpu = $null
try {
    $procs = @(Get-CimInstance -OperationTimeoutSec $cimTimeout -ClassName Win32_Processor)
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
} catch { Add-Err 'cpu' $_ }

$memory = $null
try {
    if ($null -eq $o) { throw 'operating system query failed' }
    # These two are in KB.
    $memory = [ordered]@{
        total_gb = Get-Gb ([double]$o.TotalVisibleMemorySize * 1KB)
        free_gb  = Get-Gb ([double]$o.FreePhysicalMemory * 1KB)
    }
} catch { Add-Err 'memory' $_ }

$disks = @()
try {
    $disks = @(Get-CimInstance -OperationTimeoutSec $cimTimeout -ClassName Win32_LogicalDisk -Filter 'DriveType=3' | ForEach-Object {
        [ordered]@{
            drive      = [string]$_.DeviceID
            filesystem = [string]$_.FileSystem
            size_gb    = Get-GbOrNull $_.Size
            free_gb    = Get-GbOrNull $_.FreeSpace
        }
    })
} catch { Add-Err 'disks' $_ }

$gpus = @()
try {
    $gpus = @(Get-CimInstance -OperationTimeoutSec $cimTimeout -ClassName Win32_VideoController | ForEach-Object {
        [ordered]@{ name = [string]$_.Name; driver_version = [string]$_.DriverVersion }
    })
} catch { Add-Err 'gpus' $_ }

$network = @()
try {
    $network = @(Get-CimInstance -OperationTimeoutSec $cimTimeout -ClassName Win32_NetworkAdapterConfiguration -Filter 'IPEnabled=TRUE' | ForEach-Object {
        $ips = @($_.IPAddress | Where-Object { $_ -match '^\d+\.\d+\.\d+\.\d+$' } | ForEach-Object { [string]$_ })
        [ordered]@{
            description = [string]$_.Description
            mac         = [string]$_.MACAddress
            ipv4        = $ips
            gateway     = @($_.DefaultIPGateway | Where-Object { $_ } | ForEach-Object { [string]$_ })
            dns         = @($_.DNSServerSearchOrder | Where-Object { $_ } | ForEach-Object { [string]$_ })
        }
    })
} catch { Add-Err 'network' $_ }

# One Win32_PnPEntity query serves both the audio endpoints and the devices
# with a problem code.
$audio = $null
$problems = @()
try {
    $pnp = @(Get-CimInstance -OperationTimeoutSec $cimTimeout -ClassName Win32_PnPEntity -Filter "ConfigManagerErrorCode<>0 OR PNPClass='AudioEndpoint'")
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
    $cards = @(Get-CimInstance -OperationTimeoutSec $cimTimeout -ClassName Win32_SoundDevice | ForEach-Object {
        [ordered]@{ name = [string]$_.Name; status = [string]$_.Status }
    })
    $audio = [ordered]@{ devices = $cards; endpoints = $endpoints }
} catch { Add-Err 'audio and problem_devices' $_ }

$battery = $null
try {
    $b = Get-CimInstance -OperationTimeoutSec $cimTimeout -ClassName Win32_Battery | Select-Object -First 1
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
} catch { Add-Err 'battery' $_ }

$pending = $null
try {
    $pending = (Test-Path 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending') -or
        (Test-Path 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\RebootRequired')
    if (-not $pending) {
        $sm = Get-ItemProperty -Path 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager' -Name PendingFileRenameOperations -ErrorAction SilentlyContinue
        if ($sm -and $sm.PendingFileRenameOperations) { $pending = $true }
    }
    $pending = [bool]$pending
} catch { Add-Err 'pending_reboot' $_ }

# Defender can hang, so it runs as a job with a time limit; it goes last.
$defender = $null
$job = $null
try {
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
    if (Wait-Job -Job $job -Timeout 8) {
        $r = Receive-Job -Job $job -ErrorAction Stop
        $defender = [ordered]@{
            antivirus_enabled      = [bool]$r.antivirus_enabled
            realtime_protection    = [bool]$r.realtime_protection
            signature_age_days     = [int]$r.signature_age_days
            signature_last_updated = $r.signature_last_updated
        }
    } else {
        [void]$errors.Add('defender: no answer within 8 seconds')
    }
} catch { Add-Err 'defender' $_ }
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
