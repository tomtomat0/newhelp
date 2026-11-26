package helper

import (
	"context"
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"golang.org/x/sys/windows"
)

func TestClassifierReadOnly(t *testing.T) {
	t.Parallel()
	c := NewPowerShellClassifier()
	for _, script := range []string{
		// From the plan.
		`Get-Service`,
		`gci C:\ | ? Length -gt 0 | select Name`,
		`Get-PnpDevice -Class MEDIA | Format-Table`,
		`"a,b".Split(",")`,
		`whoami /groups`,
		// Common diagnostic patterns.
		`Get-ChildItem C:\ 2>$null`,
		`Get-Service | Where-Object { $_.Status -eq 'Running' } | Select-Object Name, @{n='Len';e={$_.Name.Length}}`,
		`$s = Get-Service; $s.Count`,
		`'a b'.Replace('a', 'b')`,
		`[string]::Join(',', @(1, 2))`,
		`ipconfig /all`,
		`Get-WinEvent -LogName System -MaxEvents 5 | Format-List`,
		`"Name: $((Get-Item C:\Windows).Name)"`,
		`[int]$n = 5; $n`,
		`foreach ($s in Get-Service) { $s.Name.ToUpper() }`,
		`Get-CimInstance Win32_OperatingSystem | Select-Object Caption, Version`,
		`$ErrorActionPreference = 'Stop'; Get-Item C:\Windows`,
		`Get-Process | Sort-Object CPU -Descending | Select-Object -First 5 | Format-Table -AutoSize`,
		`Get-Date | ConvertTo-Json`,
		`tasklist /svc; ping -n 1 127.0.0.1; hostname`,
		`try { Get-Item C:\nonexistent -ErrorAction Stop } catch [System.Management.Automation.ItemNotFoundException] { 'missing' }`,
		`Get-Service | Out-Null`,
		// The named-cmdlet allowlist still covers common diagnostics.
		`Get-PnpDevice -Class AudioEndpoint`,
		`Get-CimInstance Win32_OperatingSystem`,
		`Get-ChildItem C:\ | Select Name`,
		`Get-Content C:\Windows\win.ini`,
		`Test-Path C:\x`,
		`Get-NetAdapter | ft`,
		`Get-ChildItem C:\Windows -File -Filter *.log -Recurse`,
		`Get-WinEvent System -MaxEvents 3`,
		`Get-ScheduledTask -TaskPath \Microsoft\Windows\`,
		`nslookup example.com`,
		`nslookup -type=mx example.com 8.8.8.8`,
		// Listed WMI classes, named literally, in root\cimv2.
		`Get-WmiObject Win32_BIOS`,
		`Get-WmiObject -Class Win32_NetworkAdapterConfiguration -Filter "IPEnabled = TRUE"`,
		`Get-CimInstance -ClassName Win32_Service -Filter "Name='Audiosrv'" -ErrorAction Stop`,
		`Get-CimInstance Win32_LogicalDisk -Namespace root\cimv2 -Property DeviceID, FreeSpace`,
		`Get-CimClass Win32_Process`,
		`Get-CimInstance Win32_Process -Property Name,ProcessId -Filter "Name='explorer.exe'"`,
		`Get-WmiObject Win32_Service Name, State -Filter "StartMode = 'Auto'"`,
		`Get-CimInstance Win32_Volume -Property *`,
		`Get-CimInstance Win32_Service -Filter "Name LIKE 'Audio%' AND State = 'Running'"`,
		`Get-Help Get-Date -Examples`,
		`Get-Help about_Execution_Policies`,
		// ComputerName is the host to test here, not one to run on.
		`Test-Connection 127.0.0.1 -Count 1`,
		`Test-NetConnection -ComputerName example.com -Port 443`,
		`systeminfo /fo csv`,
		`driverquery /v`,
	} {
		t.Run(script, func(t *testing.T) {
			t.Parallel()
			ok, reason, err := c.ReadOnly(context.Background(), script)
			if err != nil {
				t.Fatalf("ReadOnly: %v", err)
			}
			if !ok {
				t.Fatalf("not read-only: %s", reason)
			}
		})
	}
}

func TestClassifierNotReadOnly(t *testing.T) {
	t.Parallel()
	c := NewPowerShellClassifier()
	for _, tc := range []struct{ script, reason string }{
		// From the plan.
		{`Restart-Service Audiosrv`, "Restart-Service"},
		{`Get-Date > C:\x.txt`, "redirect"},
		{`[IO.File]::Delete('x')`, "Delete"},
		{`& $cmd`, ""},
		{`Invoke-Expression 'Get-Date'`, "Invoke-Expression"},
		{`pnputil /remove-device X`, "pnputil"},
		{`Get-Date; Stop-Process -Id 1`, "Stop-Process"},
		{`Get-Date (`, ""},
		// Commands with a read verb that write files or change state.
		{`Get-ProcessMitigation -RegistryConfigFilePath C:\Windows\System32\drivers\etc\hosts`, "Get-ProcessMitigation"},
		{`Get-SecureBootUEFI -Name PK -OutputFilePath C:\x.bin`, "Get-SecureBootUEFI"},
		{`ConvertTo-ProcessMitigationPolicy -EMETFilePath a.xml -OutputFilePath C:\x.xml`, "ConvertTo-ProcessMitigationPolicy"},
		{`Get-StorageDiagnosticInfo -StorageSubSystemFriendlyName x -DestinationPath C:\x`, "Get-StorageDiagnosticInfo"},
		{`Get-WindowsImage -ImagePath x.wim -LogPath C:\x.log`, "Get-WindowsImage"},
		{`Get-LapsDiagnostics -ResetPassword`, "Get-LapsDiagnostics"},
		{`Format-Volume -DriveLetter D`, "Format-Volume"},
		{`Test-ComputerSecureChannel -Repair`, "Test-ComputerSecureChannel"},
		{`Get-Credential`, "Get-Credential"},
		{`Get-PackageProvider -Name NuGet -ForceBootstrap`, "Get-PackageProvider"},
		{`Get-Content C:\x.txt -OutFile C:\y.txt`, "OutFile"},
		{`Get-Help Get-Date -ShowWindow`, "ShowWindow"},
		{`Get-Help Get-Date -Sh`, "ShowWindow"},
		{`Get-Help Get-Date -Online`, "Online"},
		{`Get-Help -Path C:\x Get-Date`, "-Path"},
		{`ipconfig /release`, "ipconfig"},
		{`ipconfig.exe /flushdns`, "ipconfig"},
		// Programs reading commands from stdin.
		{"\"`nserver x`nls -d evil.example > C:\\Windows\\x.txt\" | nslookup", "nslookup"},
		{`'x' | whoami`, "whoami"},
		{`nslookup`, "nslookup"},
		{`nslookup -type=mx`, "nslookup"},
		{`nslookup - 8.8.8.8`, "nslookup"},
		{`$h = 'example.com'; nslookup $h`, "nslookup"},
		// Win32_Product makes Windows Installer check and repair every package.
		{`Get-WmiObject Win32_Product`, "Win32_Product"},
		{`Get-CimInstance Win32_Product`, "Win32_Product"},
		{`Get-CimInstance -Query 'SELECT * FROM Win32_Product'`, "Query"},
		{`Get-CimInstance -ClassName Win32_SoftwareFeature`, "Win32_SoftwareFeature"},
		// Classes that reach Windows Installer, queries, other namespaces.
		{`Get-CimInstance CIM_Product`, "CIM_Product"},
		{`Get-WmiObject -Class CIM_Product`, "CIM_Product"},
		{`Get-WmiObject -Query "SELECT * FROM CIM_Product"`, "Query"},
		{`Get-CimInstance CIM_SoftwareElement`, "CIM_SoftwareElement"},
		{`Get-CimInstance CIM_SoftwareFeature`, "CIM_SoftwareFeature"},
		{`Get-CimInstance Win32_InstalledSoftwareElement`, "Win32_InstalledSoftwareElement"},
		{`Get-CimInstance -Query "ASSOCIATORS OF {Win32_ComputerSystem.Name='X'}"`, "Query"},
		{`Get-CimInstance -Namespace root\Microsoft\Windows\Storage -ClassName Win32_Volume`, "Namespace"},
		{`Get-WmiObject -List`, "List"},
		{`Get-CimInstance -Filter "Name='x'"`, "class"},
		{`Get-CimClass Win32_OperatingSystem | Get-CimInstance`, "piping"},
		// -Property and -Filter are pasted into WQL, so they could name another class.
		{`Get-CimInstance -ClassName Win32_BIOS -Property "* FROM CIM_Product WHERE Name <> '" -Filter "' OR Name = 'x'"`, "Property"},
		{`Get-WmiObject -Class Win32_BIOS -Property "* FROM CIM_Product WHERE Name <> '" -Filter "' OR Name = 'x'"`, "Property"},
		{`Get-WmiObject Win32_BIOS "* FROM CIM_Product WHERE Name <> '" -Filter "'"`, "Property"},
		{`Get-CimInstance Win32_BIOS -Property Name, "Version FROM CIM_Product"`, "Property"},
		{`Get-CimInstance Win32_BIOS -Filter "Name IN (SELECT Name FROM CIM_Product)"`, "Filter"},
		{`Get-WmiObject Win32_BIOS -Filter "Name = 'x'; SELECT * FROM CIM_Product"`, "Filter"},
		{`Get-CimInstance Win32_BIOS -Filter "Name = 'x' OR __CLASS IN (REFERENCES OF {x})"`, "Filter"},
		// The WSMan: drive starts WinRM when read with -Force.
		{`Get-ChildItem WSMan:\localhost -Force`, "WSMan"},
		{`gci WSMan:\localhost -force`, "WSMan"},
		{`Get-ChildItem WSMan:\localhost -Fo`, "WSMan"},
		{`Get-Item WSMan:\localhost\Service -Force`, "WSMan"},
		{`Get-ChildItem wsman:\localhost`, "WSMan"},
		{`Test-Path "WSMan:\localhost"`, "WSMan"},
		{`$p = "WSMan:\localhost"; Get-ChildItem $p`, "WSMan"},
		{`${wsman:\localhost\MaxEnvelopeSizekb}`, "WSMan"},
		{`Get-ChildItem C:\ -Force`, "Force"},
		{`Get-Content C:\x.txt -Fo`, "Force"},
		// Get-Command runs the dynamicparam block of a script it is given.
		{`Get-Command \\host\share\x.ps1 -Syntax`, "Get-Command"},
		{`Get-Command C:\Users\Public\x.ps1 -Sy`, "Get-Command"},
		{`(Get-Command C:\Users\Public\x.ps1).Parameters`, "Get-Command"},
		{`Get-Command C:\Users\Public\x.ps1 | Format-List *`, "Get-Command"},
		{`gcm Get-Date`, "Get-Command"},
		{`Get-Help C:\Users\Public\x.ps1`, "Get-Help"},
		{`Get-Help \\host\share\x.ps1 -Full`, "Get-Help"},
		{`$c = 'Win32_' + 'Product'; Get-CimInstance $c`, "Get-CimInstance"},
		{`$c = 'Product'; Get-CimInstance "Win32_$c"`, "Get-CimInstance"},
		{`Get-CimClass -ClassName Win32_P* | Get-CimInstance`, "Win32_P*"},
		// Other writing commands.
		{`Get-Date | Out-File C:\x.txt`, "Out-File"},
		{`Get-Date | Tee-Object C:\x.txt`, "Tee-Object"},
		{`Get-Date >> C:\x.txt`, "redirect"},
		{`Get-Date 2> C:\x.txt`, "redirect"},
		{`"$(Remove-Item C:\x)"`, "Remove-Item"},
		{`function Get-Foo { Remove-Item x }; Get-Foo`, "Remove-Item"},
		{`C:\Windows\System32\cmd.exe /c del x`, ""},
		// Methods.
		{`$x = Get-Item C:\x; $x.Delete()`, "Delete"},
		{`(Get-Item C:\a.txt).Replace('C:\b.txt', $null)`, "Replace"},
		{`(Get-WmiObject Win32_Volume).Format('NTFS')`, "Format"},
		{`[IO.File]::Replace('a', 'b', 'c')`, "Replace"},
		{`[ScriptBlock]::Create('Remove-Item x')`, "Create"},
		{`{ Get-Date }.Invoke()`, "Invoke"},
		{`$m = 'Delete'; (Get-Item x).$m()`, ""},
		{`Get-Process notepad | ForEach-Object Kill`, "ForEach-Object"},
		{`Get-Process notepad | % -MemberName Kill`, "ForEach-Object"},
		{`(Get-Process notepad).ForEach('Kill')`, "ForEach"},
		// Assignments.
		{`$env:PATH = 'x'`, "env:PATH"},
		{`${C:\x.txt} = 'data'`, "C:"},
		{`$alias:ls = 'Remove-Item'`, "alias:ls"},
		{`(Get-Item C:\x.txt).IsReadOnly = $true`, "IsReadOnly"},
		{`$h = @{}; $h['a'] = 1`, ""},
		{`$PSDefaultParameterValues = @{'ForEach-Object:MemberName' = 'Kill'}`, "PSDefaultParameterValues"},
		{`foreach ($PSDefaultParameterValues in @(@{})) { }`, "PSDefaultParameterValues"},
		// Types whose conversion has side effects.
		{`[System.IO.StreamWriter]'C:\x.txt'`, "StreamWriter"},
		{`'C:\x.txt' -as [System.IO.StreamWriter]`, "StreamWriter"},
		// Ways to run a script block that is not written out in the script.
		{`$p = @{MemberName = 'Kill'}; Get-Process | ForEach-Object @p`, "ForEach-Object"},
		{`$sb = Get-Content function:Clear-DnsClientCache; 1 | Sort-Object -Property $sb`, "Sort-Object"},
		{`$sb = Get-Content function:Clear-DnsClientCache; 'x' | Get-Item -LiteralPath $sb`, "Get-Item"},
		{`'a' -split (Get-Content function:Clear-DnsClientCache)`, "split"},
		// Statements that load or define code.
		{`using module Foo`, ""},
		{`using namespace System.IO`, "using"},
		{"#requires -Modules Foo\nGet-Date", "requires"},
		{`class X { }`, "class"},
		// Reaching other computers with the helpee's credentials.
		{`Get-Service -ComputerName x`, "ComputerName"},
		{`Get-Service -Cn x`, "ComputerName"},
		{`Get-Service -Comp x`, "ComputerName"},
		{`Get-HotFix -ComputerName x`, "ComputerName"},
		{`Get-Counter -ComputerName x`, "ComputerName"},
		{`Get-Process -ComputerName x`, "ComputerName"},
		{`Get-WinEvent -LogName System -ComputerName x`, "ComputerName"},
		{`Get-NetAdapter -CimSession x`, "CimSession"},
		{`Get-NetIPAddress -Cim x`, "CimSession"},
		{`systeminfo /s x`, "systeminfo"},
		{`systeminfo.exe /S x /U y`, "systeminfo"},
		{`tasklist /S x`, "tasklist"},
		{`tasklist -s x`, "tasklist"},
		{`tasklist '/s' x`, "tasklist"},
		{`driverquery /s x`, "driverquery"},
		{`$a = '/s'; tasklist $a x`, "tasklist"},
		// Shows BitLocker recovery passwords.
		{`Get-BitLockerVolume`, "Get-BitLockerVolume"},
	} {
		t.Run(tc.script, func(t *testing.T) {
			t.Parallel()
			ok, reason, err := c.ReadOnly(context.Background(), tc.script)
			if err != nil {
				t.Fatalf("ReadOnly: %v", err)
			}
			if ok {
				t.Fatal("classified as read-only")
			}
			if reason == "" || !strings.Contains(strings.ToLower(reason), strings.ToLower(tc.reason)) {
				t.Fatalf("reason %q does not mention %q", reason, tc.reason)
			}
		})
	}
}

func TestClassifierReasonNamesCommand(t *testing.T) {
	t.Parallel()
	_, reason, err := NewPowerShellClassifier().ReadOnly(context.Background(), `Restart-Service Audiosrv`)
	if err != nil {
		t.Fatal(err)
	}
	if reason != "Restart-Service is not read-only" {
		t.Fatalf("reason = %q", reason)
	}
}

func TestClassifierDoesNotRunScript(t *testing.T) {
	t.Parallel()
	marker := filepath.Join(t.TempDir(), "marker")
	ok, _, err := NewPowerShellClassifier().ReadOnly(context.Background(), "New-Item -ItemType File -Path '"+marker+"'")
	if err != nil || ok {
		t.Fatalf("ReadOnly = %v, %v; want not read-only", ok, err)
	}
	if _, err := os.Stat(marker); !errors.Is(err, fs.ErrNotExist) {
		t.Fatalf("classifying ran the script: stat error %v", err)
	}
}

func TestClassifierTimeout(t *testing.T) {
	t.Parallel()
	_, _, err := psClassifier{timeout: time.Millisecond}.ReadOnly(context.Background(), `Get-Date`)
	if err == nil || !strings.Contains(err.Error(), "no answer") {
		t.Fatalf("err = %v, want a timeout error", err)
	}
}

func TestClassifierCancelled(t *testing.T) {
	t.Parallel()
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if _, _, err := NewPowerShellClassifier().ReadOnly(ctx, `Get-Date`); err == nil {
		t.Fatal("ReadOnly with a cancelled context returned no error")
	}
}

// TestClassifierEnvSystemOnly: the classifier's environment has exactly one
// PSModulePath, the system one, whatever case the inherited one had; the
// rest is kept.
func TestClassifierEnvSystemOnly(t *testing.T) {
	t.Parallel()
	const sys = `C:\Windows\system32\WindowsPowerShell\v1.0\Modules;C:\Program Files\WindowsPowerShell\Modules`
	env := withModulePath([]string{
		`PATH=C:\Windows`,
		`psmodulepath=C:\Users\oma\Documents\WindowsPowerShell\Modules;C:\Program Files\WindowsPowerShell\Modules`,
		`=C:=C:\Users\oma`,
		`PSModulePath=C:\evil`,
		`PSModulePathX=keep`,
	}, sys)
	want := []string{`PATH=C:\Windows`, `=C:=C:\Users\oma`, `PSModulePathX=keep`, "PSModulePath=" + sys}
	if strings.Join(env, "|") != strings.Join(want, "|") {
		t.Fatalf("env = %q, want %q", env, want)
	}
}

func TestSystemModulePath(t *testing.T) {
	t.Parallel()
	p, err := systemModulePath()
	if err != nil {
		t.Fatal(err)
	}
	sys, err := windows.GetSystemDirectory()
	if err != nil {
		t.Fatal(err)
	}
	pf, err := windows.KnownFolderPath(windows.FOLDERID_ProgramFiles, 0)
	if err != nil {
		t.Fatal(err)
	}
	if want := sys + `\WindowsPowerShell\v1.0\Modules;` + pf + `\WindowsPowerShell\Modules`; p != want {
		t.Fatalf("systemModulePath = %q, want %q", p, want)
	}
}

// TestClassifierModulePathReal: the classifier's PowerShell sees only the
// system module folders, even with a user folder in the inherited
// PSModulePath (and the one Windows PowerShell adds for the user at start).
func TestClassifierModulePathReal(t *testing.T) {
	user := t.TempDir()
	t.Setenv("PSModulePath", user+";"+os.Getenv("PSModulePath"))
	sys, err := windows.GetSystemDirectory()
	if err != nil {
		t.Fatal(err)
	}
	pf, err := windows.KnownFolderPath(windows.FOLDERID_ProgramFiles, 0)
	if err != nil {
		t.Fatal(err)
	}
	res, err := runClassifierPowerShell(context.Background(), `[Console]::Out.Write($env:PSModulePath)`, nil, 30*time.Second, 1<<16)
	if err != nil || res.ExitCode != 0 {
		t.Fatalf("run: %v, exit %d, stderr %s", err, res.ExitCode, res.Stderr)
	}
	got := strings.TrimSpace(res.Stdout)
	if got == "" {
		t.Fatal("PSModulePath is empty")
	}
	for _, entry := range strings.Split(got, ";") {
		e := strings.ToLower(entry)
		if !strings.HasPrefix(e, strings.ToLower(sys)+`\`) && !strings.HasPrefix(e, strings.ToLower(pf)+`\`) {
			t.Errorf("PSModulePath entry %q is outside %s and %s (all: %q)", entry, sys, pf, got)
		}
	}

	// The classifier still works with it: autoloaded modules come from there.
	ok, reason, err := NewPowerShellClassifier().ReadOnly(context.Background(), `Get-Service | Where-Object Status -eq Running | Select-Object -First 1 | ConvertTo-Json`)
	if err != nil || !ok {
		t.Fatalf("ReadOnly = %v, %q, %v", ok, reason, err)
	}
}
