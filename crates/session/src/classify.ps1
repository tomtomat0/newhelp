# Decides whether a PowerShell script only reads, without running it.
# Prints one line of JSON: {"readonly":bool,"reason":string}. reason names the
# first construct that may change the computer. Anything not known to be
# read-only is not read-only.
param([string]$Script)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2

$AstNs = 'System.Management.Automation.Language.'

# The only cmdlets a read-only script may run. A verb such as Get- is no
# guarantee: Get-SecureBootUEFI -OutputFilePath and Get-WindowsImage -LogPath
# write files, Get-LapsDiagnostics -ResetPassword resets a password.
$readCommands = @(
    # Files and registry.
    'Get-ChildItem', 'Get-Item', 'Get-ItemProperty', 'Get-ItemPropertyValue', 'Get-Content', 'Get-Acl',
    'Get-FileHash', 'Test-Path', 'Resolve-Path', 'Get-Location', 'Get-PSDrive', 'Select-String',
    # Services, processes, scheduled tasks.
    'Get-Service', 'Get-Process', 'Get-ScheduledTask', 'Get-ScheduledTaskInfo',
    # Devices and storage.
    'Get-PnpDevice', 'Get-PnpDeviceProperty', 'Get-Volume', 'Get-Disk', 'Get-PhysicalDisk', 'Get-Partition',
    'Get-Printer', 'Get-PrintJob',
    # System information.
    'Get-ComputerInfo', 'Get-HotFix', 'Get-WinEvent', 'Get-EventLog', 'Get-CimInstance', 'Get-WmiObject',
    'Get-CimClass', 'Get-Counter', 'Get-AppxPackage', 'Get-TimeZone', 'Get-Culture', 'Get-UICulture',
    'Get-Date', 'Get-Host',
    # Network.
    'Get-NetAdapter', 'Get-NetIPAddress', 'Get-NetIPConfiguration', 'Get-NetConnectionProfile', 'Get-NetRoute',
    'Get-NetNeighbor', 'Get-NetTCPConnection', 'Get-NetUDPEndpoint', 'Get-DnsClientServerAddress',
    'Get-SmbShare', 'Test-Connection', 'Test-NetConnection', 'Resolve-DnsName',
    # Users and security.
    # Not Get-BitLockerVolume: it shows recovery passwords.
    'Get-LocalUser', 'Get-LocalGroup', 'Get-LocalGroupMember', 'Get-MpComputerStatus',
    # PowerShell itself. Not Get-Command: for a script path it runs the
    # script's dynamicparam block.
    'Get-Help', 'Get-Member', 'Get-Alias',
    # Pipeline, conversion and output.
    'Select-Object', 'Where-Object', 'ForEach-Object', 'Sort-Object', 'Group-Object', 'Measure-Object',
    'Measure-Command', 'Compare-Object', 'Format-Table', 'Format-List', 'Format-Wide', 'Format-Custom',
    'Format-Hex', 'ConvertTo-Json', 'ConvertTo-Csv', 'ConvertTo-Html', 'ConvertTo-Xml', 'ConvertFrom-Json',
    'ConvertFrom-Csv', 'ConvertFrom-StringData', 'Out-String', 'Out-Null', 'Write-Output', 'Write-Host'
)
$readPrograms = 'whoami', 'hostname', 'ipconfig', 'systeminfo', 'ping', 'nslookup', 'tracert',
    'driverquery', 'tasklist'
# These programs query another computer, with the helpee's credentials, when
# given /s (or -s).
$remotePrograms = 'systeminfo', 'tasklist', 'driverquery'
# ipconfig also releases and renews leases and flushes the DNS cache.
$ipconfigArgs = '/all', '-all', '/displaydns', '-displaydns', '/allcompartments', '-allcompartments', '/?', '-?'
# Parameters that may write, export, reset, repair or install, open a window
# (Get-Help -Online, -ShowWindow), or reach another computer with the
# helpee's credentials; a second layer behind $readCommands.
$deniedParamPattern = 'Path$|File|Folder|Destination|Log|Scratch|Output|Export|Reset|Repair|Install|Bootstrap|Force|^Online$|^ShowWindow$|^ComputerName$|^CimSession$|^Session$'
# Parameters matching $deniedParamPattern that only choose what to read.
# Never -Force: with it, reading the WSMan: drive starts the WinRM service.
$allowedParams = @{
    'Get-ChildItem'         = 'Path', 'LiteralPath', 'File'
    'Get-Item'              = 'Path', 'LiteralPath'
    'Get-ItemProperty'      = 'Path', 'LiteralPath'
    'Get-ItemPropertyValue' = 'Path', 'LiteralPath'
    'Get-Content'           = 'Path', 'LiteralPath'
    'Get-Acl'               = 'Path', 'LiteralPath'
    'Get-FileHash'          = 'Path', 'LiteralPath'
    'Test-Path'             = 'Path', 'LiteralPath'
    'Resolve-Path'          = 'Path', 'LiteralPath'
    'Select-String'         = 'Path', 'LiteralPath'
    'Format-Hex'            = 'Path', 'LiteralPath'
    'Get-WinEvent'          = 'Path', 'LogName', 'ListLog'
    'Get-EventLog'          = 'LogName'
    'Get-ScheduledTask'     = 'TaskPath'
    'Get-ScheduledTaskInfo' = 'TaskPath'
    # The host to test, not one to run on.
    'Test-Connection'       = 'ComputerName'
    'Test-NetConnection'    = 'ComputerName'
}
# WMI cmdlets may only read these classes in root\cimv2, named literally, with
# no query: enumerating some classes has side effects (Win32_Product, its
# superclass CIM_Product and other Windows Installer classes make Windows
# Installer check and repair every installed package, KB974524). None of these
# classes, nor their subclasses, is served by the Windows Installer provider.
$wmiClasses = @(
    'Win32_OperatingSystem', 'Win32_ComputerSystem', 'Win32_BIOS', 'Win32_Processor', 'Win32_PhysicalMemory',
    'Win32_TimeZone', 'Win32_LogicalDisk', 'Win32_DiskDrive', 'Win32_Volume', 'Win32_NetworkAdapter',
    'Win32_NetworkAdapterConfiguration', 'Win32_SoundDevice', 'Win32_VideoController', 'Win32_PnPEntity',
    'Win32_PnPSignedDriver', 'Win32_SystemDriver', 'Win32_Printer', 'Win32_Battery', 'Win32_DesktopMonitor',
    'Win32_Service', 'Win32_Process', 'Win32_StartupCommand', 'Win32_QuickFixEngineering', 'Win32_UserAccount',
    'Win32_Share'
)
$commonParams = 'ErrorAction', 'WarningAction', 'InformationAction', 'ErrorVariable', 'WarningVariable',
    'InformationVariable', 'OutVariable', 'OutBuffer', 'PipelineVariable', 'Verbose', 'Debug'
# The parameters each WMI cmdlet may be given, besides common parameters.
$wmiParams = @{
    'Get-CimInstance' = 'ClassName', 'Namespace', 'Filter', 'Property', 'KeyOnly', 'OperationTimeoutSec'
    'Get-WmiObject'   = 'Class', 'Namespace', 'Filter', 'Property'
    'Get-CimClass'    = 'ClassName', 'Namespace'
}
$wmiNamespaces = 'root\cimv2', 'root/cimv2'
# Commands that run script blocks given as arguments: their arguments must be
# written out in the script, so no script block can come from elsewhere.
$scriptCommands = 'ForEach-Object', 'Where-Object', 'Sort-Object', 'Group-Object', 'Select-Object',
    'Measure-Object', 'Measure-Command', 'Compare-Object', 'ConvertTo-Html',
    'Format-Table', 'Format-List', 'Format-Wide', 'Format-Custom'
$foreachParams = 'begin', 'process', 'end', 'remainingscripts'
# Methods that only compute. Join and Format only as [string]::Join and
# [string]::Format (Win32_Volume has a Format method); Replace only on strings
# (FileInfo.Replace replaces a file).
$readMethods = 'ToString', 'Split', 'Trim', 'TrimStart', 'TrimEnd', 'Substring', 'Contains',
    'StartsWith', 'EndsWith', 'ToLower', 'ToUpper', 'IndexOf', 'PadLeft', 'PadRight', 'GetType'
$stringStaticMethods = 'Join', 'Format'
# Types a value may be converted to; converting to other types can run
# constructors such as [IO.StreamWriter]'C:\file', which creates the file.
$safeTypes = 'string', 'char', 'bool', 'boolean', 'byte', 'sbyte', 'int', 'int16', 'int32', 'int64',
    'uint16', 'uint32', 'uint64', 'long', 'short', 'ushort', 'uint', 'ulong', 'double', 'single', 'float',
    'decimal', 'bigint', 'numerics.biginteger', 'datetime', 'timespan', 'version', 'guid', 'array',
    'object', 'hashtable', 'collections.hashtable', 'ordered', 'pscustomobject', 'psobject',
    'management.automation.psobject', 'regex', 'text.regularexpressions.regex', 'xml', 'xml.xmldocument',
    'ipaddress', 'net.ipaddress', 'uri', 'switch', 'void', 'collections.arraylist'
$safeAttributes = 'CmdletBinding', 'Parameter', 'Alias', 'OutputType', 'AllowNull', 'AllowEmptyString',
    'AllowEmptyCollection', 'ValidateNotNull', 'ValidateNotNullOrEmpty', 'ValidateSet', 'ValidateRange',
    'ValidatePattern', 'ValidateLength', 'ValidateCount', 'ValidateScript'

$aliases = @{}
foreach ($a in Get-Alias) {
    $target = $a.ResolvedCommandName
    if (-not $target) { $target = $a.Definition }
    $aliases[$a.Name] = $target
}

function Test-Type([string]$Name) {
    $n = $Name.ToLowerInvariant()
    while ($n.EndsWith('[]')) { $n = $n.Substring(0, $n.Length - 2) }
    if ($n.StartsWith('system.')) { $n = $n.Substring(7) }
    return $safeTypes -contains $n
}

# The expression a statement consists of, if it is just one expression.
function Get-StatementExpression($Statement) {
    if ($Statement -is ($AstNs + 'PipelineAst') -and $Statement.PipelineElements.Count -eq 1) {
        $e = $Statement.PipelineElements[0]
        if ($e -is ($AstNs + 'CommandExpressionAst') -and $e.Redirections.Count -eq 0) { return $e.Expression }
    }
    return $null
}

# An inert argument is written out in the script: it cannot hold a script
# block from anywhere else.
function Test-Inert($Ast) {
    if ($null -eq $Ast) { return $false }
    if ($Ast -is ($AstNs + 'ConstantExpressionAst') -or
        $Ast -is ($AstNs + 'ExpandableStringExpressionAst') -or
        $Ast -is ($AstNs + 'ScriptBlockExpressionAst')) { return $true }
    if ($Ast -is ($AstNs + 'CommandParameterAst')) {
        return ($null -eq $Ast.Argument) -or (Test-Inert $Ast.Argument)
    }
    if ($Ast -is ($AstNs + 'VariableExpressionAst')) {
        return (-not $Ast.Splatted) -and $Ast.VariablePath.IsUnqualified -and
            ('true', 'false', 'null' -contains $Ast.VariablePath.UserPath)
    }
    if ($Ast -is ($AstNs + 'UnaryExpressionAst')) {
        return ('Minus', 'Plus' -contains $Ast.TokenKind) -and (Test-Inert $Ast.Child)
    }
    if ($Ast -is ($AstNs + 'ArrayLiteralAst')) {
        foreach ($e in $Ast.Elements) { if (-not (Test-Inert $e)) { return $false } }
        return $true
    }
    if ($Ast -is ($AstNs + 'HashtableAst')) {
        foreach ($kv in $Ast.KeyValuePairs) {
            if (-not (Test-Inert $kv.Item1)) { return $false }
            if (-not (Test-Inert (Get-StatementExpression $kv.Item2))) { return $false }
        }
        return $true
    }
    if ($Ast -is ($AstNs + 'ParenExpressionAst')) {
        return Test-Inert (Get-StatementExpression $Ast.Pipeline)
    }
    if ($Ast -is ($AstNs + 'ArrayExpressionAst')) {
        foreach ($s in $Ast.SubExpression.Statements) {
            if (-not (Test-Inert (Get-StatementExpression $s))) { return $false }
        }
        return $true
    }
    return $false
}

# A constant argument is a literal: no variable, subexpression or script block.
function Test-Constant($Ast) {
    if ($Ast -is ($AstNs + 'ConstantExpressionAst')) { return $true }
    if ($Ast -is ($AstNs + 'ExpandableStringExpressionAst')) { return $Ast.NestedExpressions.Count -eq 0 }
    if ($Ast -is ($AstNs + 'CommandParameterAst')) {
        return ($null -eq $Ast.Argument) -or (Test-Constant $Ast.Argument)
    }
    if ($Ast -is ($AstNs + 'VariableExpressionAst')) { return Test-Inert $Ast }
    if ($Ast -is ($AstNs + 'UnaryExpressionAst')) {
        return ('Minus', 'Plus' -contains $Ast.TokenKind) -and (Test-Constant $Ast.Child)
    }
    if ($Ast -is ($AstNs + 'ArrayLiteralAst')) {
        foreach ($e in $Ast.Elements) { if (-not (Test-Constant $e)) { return $false } }
        return $true
    }
    return $false
}

# The full names of the parameters Command may bind: what PowerShell's static
# binder binds (positional arguments included), and every parameter each
# written name can stand for (it may be an ambiguous prefix or an alias).
function Get-ParameterNames($Command, [string]$Name) {
    $names = @()
    try {
        $names += @([System.Management.Automation.Language.StaticParameterBinder]::BindCommand($Command, $true).BoundParameters.Keys)
    } catch { }
    $params = @()
    try {
        $info = Get-Command -Name $Name -CommandType Cmdlet, Function -ErrorAction Stop | Select-Object -First 1
        $params = @($info.Parameters.Values)
    } catch { }
    foreach ($e in $Command.CommandElements) {
        if ($e -isnot ($AstNs + 'CommandParameterAst')) { continue }
        $written = $e.ParameterName
        $exact = @($params | Where-Object { $_.Name -eq $written -or $_.Aliases -contains $written })
        if ($exact.Count -eq 0) {
            $exact = @($params | Where-Object { $_.Name.StartsWith($written, [StringComparison]::OrdinalIgnoreCase) })
        }
        if ($exact.Count -eq 0) { $names += $written } else { $names += @($exact | ForEach-Object { $_.Name }) }
    }
    return $names
}

# Why assigning to Target may change the computer, or $null.
function Get-TargetProblem($Target) {
    if ($Target -is ($AstNs + 'ConvertExpressionAst')) { return Get-TargetProblem $Target.Child }
    if ($Target -is ($AstNs + 'ArrayLiteralAst')) {
        foreach ($e in $Target.Elements) {
            $p = Get-TargetProblem $e
            if ($p) { return $p }
        }
        return $null
    }
    if ($Target -is ($AstNs + 'VariableExpressionAst') -and -not $Target.VariablePath.IsDriveQualified) {
        return $null
    }
    return "assignment to $($Target.Extent.Text) is not read-only"
}

# The strings an argument consists of (a string or a list of strings), or $null.
function Get-StringValues($Ast) {
    $items = @($Ast)
    if ($Ast -is ($AstNs + 'ArrayLiteralAst')) { $items = @($Ast.Elements) }
    $values = @()
    foreach ($i in $items) {
        if ($i -is ($AstNs + 'StringConstantExpressionAst') -or
            ($i -is ($AstNs + 'ExpandableStringExpressionAst') -and $i.NestedExpressions.Count -eq 0)) {
            $values += [string]$i.Value
        } else {
            return $null
        }
    }
    return ,$values
}

# Why the WMI cmdlet Command may change the computer, or $null: only a listed
# class in root\cimv2, named literally.
function Get-WmiProblem($Command, [string]$Name, [int]$Position, $Elements) {
    if ($Position -gt 0) { return "piping into $Name is not read-only" }
    foreach ($e in $Elements) {
        if (-not (Test-Constant $e)) { return "$Name may only be given constant values, not $($e.Extent.Text)" }
    }
    $binding = $null
    try { $binding = [System.Management.Automation.Language.StaticParameterBinder]::BindCommand($Command, $true) } catch { }
    if (-not $binding -or $binding.BindingExceptions.Count -gt 0) { return "the arguments of $Name could not be checked" }
    $classParam = $wmiParams[$Name][0]
    $class = $null
    foreach ($key in $binding.BoundParameters.Keys) {
        if ($commonParams -contains $key) { continue }
        if ($wmiParams[$Name] -notcontains $key) { return "$Name -$key is not read-only" }
        $values = Get-StringValues $binding.BoundParameters[$key].Value
        if ($null -eq $values) { return "$Name -$key may only be given strings" }
        $value = $values -join ','
        # The cmdlets paste -Property and -Filter into a WQL query, so they
        # must not be able to name another class.
        if ($key -eq 'Property') {
            foreach ($v in $values) {
                if ($v -notmatch '^([A-Za-z_][A-Za-z0-9_]*|\*)$') { return "$Name -Property $v is not read-only" }
            }
        }
        if ($key -eq 'Filter' -and $value -match '\b(FROM|SELECT|ASSOCIATORS|REFERENCES)\b|;') {
            return "$Name -Filter $value is not read-only"
        }
        if ($key -eq 'Namespace' -and $wmiNamespaces -notcontains $value) { return "$Name -Namespace $value is not read-only" }
        if ($key -eq $classParam) { $class = $value }
    }
    if (-not $class) { return "$Name without a class name is not read-only" }
    if ($wmiClasses -notcontains $class) { return "$Name of WMI class $class is not read-only" }
    return $null
}

# Why the command may change the computer, or $null.
function Get-CommandProblem($Command) {
    $name = $Command.GetCommandName()
    if (-not $name) { return "running a command whose name is computed ($($Command.Extent.Text)) is not read-only" }
    if ($aliases.ContainsKey($name)) { $name = $aliases[$name] }
    if ($name -match '[\\/:]') { return "running $name by path is not read-only" }
    $program = $name -replace '\.exe$', ''
    $elements = @($Command.CommandElements | Select-Object -Skip 1)

    $position = 0
    if ($Command.Parent -is ($AstNs + 'PipelineAst')) { $position = $Command.Parent.PipelineElements.IndexOf($Command) }

    if ($readPrograms -contains $program) {
        # Piped data reaches the program's stdin, where interactive nslookup
        # takes commands such as "ls -d domain > file".
        if ($position -gt 0) { return "piping into $program is not read-only" }
        if ($program -eq 'ipconfig') {
            foreach ($e in $elements) {
                if (-not ($e -is ($AstNs + 'StringConstantExpressionAst') -or $e -is ($AstNs + 'CommandParameterAst')) -or
                    $ipconfigArgs -notcontains $e.Extent.Text) {
                    return "ipconfig $($e.Extent.Text) is not read-only"
                }
            }
        }
        if ($program -eq 'nslookup') {
            $hostGiven = $false
            foreach ($e in $elements) {
                if ($e -is ($AstNs + 'StringConstantExpressionAst')) { $text = $e.Value }
                elseif ($e -is ($AstNs + 'CommandParameterAst')) { $text = $e.Extent.Text }
                else { return "nslookup may only be given values written out in the script, not $($e.Extent.Text)" }
                if ($text -eq '-') { return 'interactive nslookup is not read-only' }
                if (-not $text.StartsWith('-')) { $hostGiven = $true }
            }
            if (-not $hostGiven) { return 'interactive nslookup (no host name) is not read-only' }
        }
        if ($remotePrograms -contains $program) {
            foreach ($e in $elements) {
                if ($e -is ($AstNs + 'StringConstantExpressionAst')) { $text = $e.Value }
                elseif ($e -is ($AstNs + 'CommandParameterAst')) { $text = $e.Extent.Text }
                else { return "$program may only be given values written out in the script, not $($e.Extent.Text)" }
                if ($text -match '^[/-]s($|:)') { return "$program $text (another computer) is not read-only" }
            }
        }
        return $null
    }
    if ($readCommands -notcontains $name) { return "$name is not read-only" }

    $allowed = @()
    if ($allowedParams.ContainsKey($name)) { $allowed = @($allowedParams[$name]) }
    foreach ($p in (Get-ParameterNames $Command $name)) {
        if ($p -match $deniedParamPattern -and $allowed -notcontains $p) { return "$name -$p is not read-only" }
    }

    if ($wmiParams.ContainsKey($name)) { return Get-WmiProblem $Command $name $position $elements }

    if ($name -eq 'Get-Help') {
        # Not for script files, whose parameters may be computed by running code.
        foreach ($e in $elements) {
            if (-not (Test-Constant $e) -or $e.Extent.Text -match '[\\/]|\.ps') {
                return "Get-Help may only be given command or topic names, not $($e.Extent.Text)"
            }
        }
    }

    if ($name -eq 'ForEach-Object') {
        # A string argument names a method to call on each object (% Kill).
        foreach ($e in $elements) {
            $ok = $e -is ($AstNs + 'ScriptBlockExpressionAst')
            if ($e -is ($AstNs + 'CommandParameterAst')) {
                $p = $e.ParameterName.ToLowerInvariant()
                $ok = $p -and @($foreachParams | Where-Object { $_.StartsWith($p) }).Count -gt 0 -and
                    ($null -eq $e.Argument -or $e.Argument -is ($AstNs + 'ScriptBlockExpressionAst'))
            }
            if (-not $ok) { return "ForEach-Object may only be given script blocks, not $($e.Extent.Text)" }
        }
        return $null
    }

    # A command that receives pipeline input runs a script block given to a
    # parameter that takes pipeline input (delay-bind).
    if ($position -gt 0 -or $scriptCommands -contains $name) {
        foreach ($e in $elements) {
            if (-not (Test-Inert $e)) {
                return "$name may only be given values written out in the script, not $($e.Extent.Text)"
            }
        }
    }
    return $null
}

# Why the node may change the computer, or $null.
function Get-NodeProblem($Node) {
    if ($Node -is ($AstNs + 'CommandAst')) { return Get-CommandProblem $Node }

    if ($Node -is ($AstNs + 'FileRedirectionAst')) {
        $l = $Node.Location
        if ($l -is ($AstNs + 'VariableExpressionAst') -and $l.VariablePath.IsUnqualified -and $l.VariablePath.UserPath -eq 'null') {
            return $null
        }
        return "redirecting output to a file ($($Node.Extent.Text)) is not read-only"
    }

    if ($Node -is ($AstNs + 'InvokeMemberExpressionAst')) {
        if ($Node.Member -isnot ($AstNs + 'StringConstantExpressionAst')) {
            return "calling a method whose name is computed ($($Node.Extent.Text)) is not read-only"
        }
        $method = $Node.Member.Value
        if ($Node.Static) {
            $type = $Node.Expression.TypeName.FullName
            if ($type -match '^(system\.)?string$' -and $stringStaticMethods -contains $method) { return $null }
            return "[$type]::$method() is not read-only"
        }
        if ($readMethods -contains $method) { return $null }
        if ($method -eq 'Replace') {
            $t = $Node.Expression
            if ($t -is ($AstNs + 'StringConstantExpressionAst') -or $t -is ($AstNs + 'ExpandableStringExpressionAst') -or
                ($t -is ($AstNs + 'ConvertExpressionAst') -and $t.Type.TypeName.FullName -match '^(system\.)?string$')) {
                return $null
            }
            return "the Replace() method is only read-only on strings (use the -replace operator)"
        }
        return "the $method() method is not read-only"
    }

    if ($Node -is ($AstNs + 'AssignmentStatementAst')) { return Get-TargetProblem $Node.Left }
    if ($Node -is ($AstNs + 'ForEachStatementAst')) { return Get-TargetProblem $Node.Variable }
    if ($Node -is ($AstNs + 'UnaryExpressionAst') -and
        ('PlusPlus', 'MinusMinus', 'PostfixPlusPlus', 'PostfixMinusMinus' -contains $Node.TokenKind)) {
        return Get-TargetProblem $Node.Child
    }

    if ($Node -is ($AstNs + 'VariableExpressionAst')) {
        if ($Node.Splatted) { return "passing parameters by splatting ($($Node.Extent.Text)) is not read-only" }
        if ($Node.VariablePath.UserPath -match '(^|:)PSDefaultParameterValues$') {
            return 'using $PSDefaultParameterValues is not read-only'
        }
        return $null
    }
    if ($Node -is ($AstNs + 'StringConstantExpressionAst') -and $Node.Value -match 'PSDefaultParameterValues') {
        return 'using $PSDefaultParameterValues is not read-only'
    }

    if ($Node -is ($AstNs + 'TypeConstraintAst')) {
        # catch [SomeException] only compares types.
        if ($Node.Parent -is ($AstNs + 'CatchClauseAst') -or (Test-Type $Node.TypeName.FullName)) { return $null }
        return "converting to [$($Node.TypeName.FullName)] is not read-only"
    }
    if ($Node -is ($AstNs + 'BinaryExpressionAst')) {
        if ($Node.Operator -eq 'As' -and -not ($Node.Right -is ($AstNs + 'TypeExpressionAst') -and (Test-Type $Node.Right.TypeName.FullName))) {
            return "converting with $($Node.Extent.Text) is not read-only"
        }
        # -split runs a script block given as its right operand.
        if ('Split', 'Isplit', 'Csplit' -contains $Node.Operator -and -not (Test-Inert $Node.Right)) {
            return "the -split operator may only be given values written out in the script, not $($Node.Right.Extent.Text)"
        }
        return $null
    }
    if ($Node -is ($AstNs + 'AttributeAst')) {
        if ($safeAttributes -contains $Node.TypeName.FullName) { return $null }
        return "the [$($Node.TypeName.FullName)] attribute is not read-only"
    }

    if ($Node -is ($AstNs + 'UsingStatementAst')) { return "using statements ($($Node.Extent.Text)) are not read-only" }
    if ($Node -is ($AstNs + 'TypeDefinitionAst')) { return "class and enum definitions are not read-only" }
    if ($Node -is ($AstNs + 'FunctionDefinitionAst') -and $Node.IsWorkflow) { return "workflows are not read-only" }
    if ($Node -is ($AstNs + 'ConfigurationDefinitionAst') -or $Node -is ($AstNs + 'DynamicKeywordStatementAst')) {
        return "configurations are not read-only"
    }
    return $null
}

function Get-ScriptProblem([string]$Text) {
    $tokens = $null
    $errors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseInput($Text, [ref]$tokens, [ref]$errors)
    if ($errors.Count -gt 0) {
        # ErrorId, not the message: messages are in the computer's language.
        return "the script has a syntax error ($($errors[0].ErrorId) at line $($errors[0].Extent.StartLineNumber))"
    }
    $req = $ast.ScriptRequirements
    if ($req -and ($req.RequiredModules.Count -gt 0 -or $req.RequiredAssemblies.Count -gt 0 -or $req.RequiresPSSnapIns.Count -gt 0)) {
        return "#requires that loads modules, assemblies or snap-ins is not read-only"
    }
    $nodes = $ast.FindAll({ $true }, $true)
    # Before any command is checked, so not even this script's static
    # parameter binding sees a WSMan: path.
    foreach ($node in $nodes) {
        $p = Get-WSManProblem $node
        if ($p) { return $p }
    }
    foreach ($node in $nodes) {
        $p = Get-NodeProblem $node
        if ($p) { return $p }
    }
    return $null
}

# The WSMan: drive starts the WinRM service when it is read with -Force, and
# a path can reach a command in ways this script does not follow, so any
# mention of it is not read-only.
function Get-WSManProblem($Node) {
    $isString = $Node -is ($AstNs + 'StringConstantExpressionAst') -or $Node -is ($AstNs + 'ExpandableStringExpressionAst')
    if (($isString -and $Node.Value -match 'wsman:') -or
        ($Node -is ($AstNs + 'VariableExpressionAst') -and $Node.VariablePath.DriveName -eq 'wsman')) {
        return 'using the WSMan: drive is not read-only (it can start the WinRM service)'
    }
    return $null
}

$problem = Get-ScriptProblem $Script
[ordered]@{ readonly = (-not $problem); reason = [string]$problem } | ConvertTo-Json -Compress
