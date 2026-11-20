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
		`$ErrorActionPreference = 'Stop'; Get-Item C:\Windows -Force`,
		`Get-Process | Sort-Object CPU -Descending | Select-Object -First 5 | Format-Table -AutoSize`,
		`Get-Date | ConvertTo-Json`,
		`tasklist /svc; ping -n 1 127.0.0.1; hostname`,
		`try { Get-Item C:\nonexistent -ErrorAction Stop } catch [System.Management.Automation.ItemNotFoundException] { 'missing' }`,
		`Get-Service | Out-Null`,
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
		// Commands with an allowlisted verb that change things.
		{`Format-Volume -DriveLetter D`, "Format-Volume"},
		{`Test-ComputerSecureChannel -Repair`, "Test-ComputerSecureChannel"},
		{`Get-Credential`, "Get-Credential"},
		{`Get-PackageProvider -Name NuGet -ForceBootstrap`, "Get-PackageProvider"},
		{`Get-Something -OutFile C:\x.txt`, "OutFile"},
		{`Get-Help Get-Date -ShowWindow`, "ShowWindow"},
		{`ipconfig /release`, "ipconfig"},
		{`ipconfig.exe /flushdns`, "ipconfig"},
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
