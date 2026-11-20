# Decides whether a PowerShell script only reads, without running it.
# Prints one line of JSON: {"readonly":bool,"reason":string}. reason names the
# first construct that may change the computer. Anything not known to be
# read-only is not read-only.
param([string]$Script)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2

$AstNs = 'System.Management.Automation.Language.'

# Commands named Verb-Noun with these verbs only read, by PowerShell convention.
$readVerbs = 'Get', 'Test', 'Select', 'Where', 'ForEach', 'Sort', 'Group', 'Measure',
    'ConvertTo', 'ConvertFrom', 'Compare', 'Resolve'
# Format is not on the verb list: Format-Volume erases a disk.
$readCommands = 'Format-Table', 'Format-List', 'Format-Wide', 'Format-Custom', 'Format-Hex',
    'Out-String', 'Out-Null', 'Write-Output', 'Write-Host'
$readPrograms = 'whoami', 'hostname', 'ipconfig', 'systeminfo', 'ping', 'nslookup', 'tracert',
    'driverquery', 'tasklist'
# ipconfig also releases and renews leases and flushes the DNS cache.
$ipconfigArgs = '/all', '-all', '/displaydns', '-displaydns', '/allcompartments', '-allcompartments', '/?', '-?'
# Commands with a read verb that change things, prompt the helpee or install software.
$deniedCommands = 'Test-ComputerSecureChannel', 'Get-WindowsUpdateLog', 'Get-Credential',
    'Get-Package', 'Get-PackageProvider', 'Get-PackageSource'
# Parameters that write a file or open a window, with the shortest prefix
# that names them (Get-Help -Online and -ShowWindow open windows).
$deniedParams = @{ outfile = 4; filepath = 5; online = 2; showwindow = 2 }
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

# Why the command may change the computer, or $null.
function Get-CommandProblem($Command) {
    $name = $Command.GetCommandName()
    if (-not $name) { return "running a command whose name is computed ($($Command.Extent.Text)) is not read-only" }
    if ($aliases.ContainsKey($name)) { $name = $aliases[$name] }
    if ($name -match '[\\/:]') { return "running $name by path is not read-only" }
    $program = $name -replace '\.exe$', ''
    $elements = @($Command.CommandElements | Select-Object -Skip 1)

    if ($readPrograms -contains $program) {
        if ($program -eq 'ipconfig') {
            foreach ($e in $elements) {
                if (-not ($e -is ($AstNs + 'StringConstantExpressionAst') -or $e -is ($AstNs + 'CommandParameterAst')) -or
                    $ipconfigArgs -notcontains $e.Extent.Text) {
                    return "ipconfig $($e.Extent.Text) is not read-only"
                }
            }
        }
        return $null
    }
    if ($deniedCommands -contains $name) { return "$name is not read-only" }
    if (-not ($readCommands -contains $name -or $name -match ('^(' + ($readVerbs -join '|') + ')-[A-Za-z0-9]+$'))) {
        return "$name is not read-only"
    }

    foreach ($e in $elements) {
        if ($e -isnot ($AstNs + 'CommandParameterAst')) { continue }
        $p = $e.ParameterName.ToLowerInvariant()
        foreach ($d in $deniedParams.Keys) {
            if ($p.Length -ge $deniedParams[$d] -and $d.StartsWith($p)) {
                return "$name -$($e.ParameterName) is not read-only"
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
    $position = 0
    if ($Command.Parent -is ($AstNs + 'PipelineAst')) { $position = $Command.Parent.PipelineElements.IndexOf($Command) }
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
    foreach ($node in $ast.FindAll({ $true }, $true)) {
        $p = Get-NodeProblem $node
        if ($p) { return $p }
    }
    return $null
}

$problem = Get-ScriptProblem $Script
[ordered]@{ readonly = (-not $problem); reason = [string]$problem } | ConvertTo-Json -Compress
