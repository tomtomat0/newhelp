# RemoteHelp

AI-first remote support for Windows. A helpee runs `helper.exe` and reads an
8-digit code to the supporter; the supporter's AI agent (Claude Code, through
MCP) then runs PowerShell on the helpee's PC. Three programs:

- `relay` pairs helper and supporter. It only forwards encrypted bytes.
- `helper.exe` runs on the helpee's PC (needs administrator rights).
- `supporter` is the MCP server for AI agents (`supporter mcp`) and a human
  shell (`supporter shell CODE`).

Build everything into `bin\` with `scripts\build.ps1` (see "Building" below).

## Quick start (test on your network)

Double-click `run.cmd` (or run `.\scripts\start-local.ps1`). It builds
everything with this PC's LAN address baked into `helper.exe`, creates a
supporter account in `local\`, runs `supporter init`, prints the next steps,
and then runs the relay in that window (Ctrl+C stops it). Options:
`-Port 9000`, `-Name Tom` (the name helpees see), `-SkipBuild`.

Then copy `bin\helper.exe` to a PC on the same network and run it, and either
register the supporter with Claude Code (the command is printed) or use
`bin\supporter.exe shell 12345678`. Allow `relay.exe` when the Windows
firewall asks.

## Owner: run the relay

```powershell
relay adduser --db accounts.json --name Tom     # prints the token once; keep it
relay serve   --db accounts.json --listen :8080
```

Accounts are read at start: restart `relay serve` after `adduser`. For TLS add
`--tls-cert cert.pem --tls-key key.pem` and use `wss://` / `https://` addresses
(strongly recommended on the internet). `bin\relay-linux-amd64` is the same
relay for a Linux server.

### Building

```powershell
$env:REMOTEHELP_RELAY = "wss://relay.example.com"   # baked into helper.exe
.\scripts\build.ps1
```

Output: `bin\relay.exe`, `bin\relay-linux-amd64`, `bin\helper.exe`,
`bin\supporter.exe`. Without `REMOTEHELP_RELAY` the script warns and
`helper.exe` must be started with `--relay URL`. If `REMOTEHELP_SIGN_CERT`
(and `REMOTEHELP_SIGN_PASS`) are set, `helper.exe` and `supporter.exe` are
signed with `signtool`. Only a certificate from a trusted code-signing
authority reduces SmartScreen warnings (planned for milestone 4); a
self-signed certificate does not avoid them.

## Supporter

1. Put `supporter.exe` somewhere on your `PATH`.
2. Save your relay and token (stored in `%APPDATA%\RemoteHelp\supporter.json`):

   ```powershell
   supporter init --relay wss://relay.example.com --token <token>
   ```

3. Register it with Claude Code:

   ```powershell
   claude mcp add remotehelp -- supporter mcp
   ```

4. Ask the helpee to start `helper.exe` and read you the code, then tell
   Claude: "connect to code 1234 5678" (tools: `connect`, `list_sessions`,
   `run_powershell`, `end_session`). Without an agent: `supporter shell CODE`.

**Modes.** When a session starts, a dialog on your PC asks for the mode.
*Supervised* (default, recommended): scripts the helper classifies as
read-only run at once; anything that may change the PC needs your approval in
a dialog showing the script and the reason (the default button is No).
*Auto*: everything runs without asking you. In both modes the helpee must
first allow the session in the helper window (by typing J or Y and pressing
Enter), and can close the window to end the session at any time.

**Approvals.** Approval dialogs only appear on your PC. A long script is cut
to 40 lines of at most 100 characters in the dialog, with a warning; decline
unless you have read the whole script elsewhere. If a dialog cannot be shown,
the change is declined.

**Trust boundary.** The mode and approvals are human decisions only as long
as the AI agent is confined to RemoteHelp's MCP tools. An agent that can run
shell commands or automate the desktop on the supporter PC could answer the
dialogs itself or read the relay token in `supporter.json`, so do not give
it that unattended. The approval hash binds which script runs, not who
approved it.

**Audit log.** Every run is recorded as one JSON line in
`%APPDATA%\RemoteHelp\audit.log` (next to `supporter.json`).

## Helpee instructions

### Deutsch

1. Laden Sie `helper.exe` herunter, die Ihnen zugeschickt wurde.
2. Öffnen Sie die Datei. Erscheint die blaue Windows-Meldung („Der Computer
   wurde durch Windows geschützt"), klicken Sie auf **Weitere Informationen**
   und dann auf **Trotzdem ausführen**.
3. Bei der Frage „Möchten Sie zulassen, dass durch diese App Änderungen an
   Ihrem Gerät vorgenommen werden?" klicken Sie auf **Ja**.
4. Im schwarzen Fenster erscheint ein 8-stelliger Code. Lesen Sie ihn der
   Person vor, die Ihnen hilft.
5. Im Fenster erscheint die Frage, ob Sie den Zugriff erlauben. Wenn Sie die
   Person kennen, tippen Sie **J** und drücken Sie die **Eingabetaste**
   (**N** und Eingabetaste lehnt ab).
6. Zum Beenden schließen Sie einfach das Fenster.

Meldet das Fenster, dass mehrere Verbindungsversuche fehlgeschlagen sind,
drücken Sie die Eingabetaste für einen neuen Code.

### English

1. Download the `helper.exe` you were sent.
2. Open it. If a blue Windows message ("Windows protected your PC") appears,
   click **More info** and then **Run anyway**.
3. When asked "Do you want to allow this app to make changes to your device?"
   click **Yes**.
4. An 8-digit code appears in the black window. Read it to the person who is
   helping you.
5. The window asks whether to allow access. If you know the person, type
   **Y** and press **Enter** (**N** and Enter declines).
6. To stop at any time, close the window.

If the window says that several connection attempts failed, press Enter for
a new code.

## Manual smoke test

Two Windows PCs: A (supporter, also runs the relay) and B (helpee, ideally a
German Windows).

1. On A: `relay adduser --db accounts.json --name Tom`, then
   `relay serve --db accounts.json --listen :8080`. Allow port 8080 in the
   firewall.
2. On A: `supporter init --relay ws://<A-ip>:8080 --token <token>` and
   `claude mcp add remotehelp -- supporter mcp`.
3. Copy `helper.exe` to B and run `helper.exe --relay ws://<A-ip>:8080`.
   Confirm the UAC prompt with Yes. The console shows an 8-digit code, in
   German on a German Windows.
4. In Claude Code on A: connect with that code. Choose Supervised in the mode
   dialog. On B, the Allow question appears (in German); type `ja` (not just
   J) and press Enter. An empty Enter or another answer asks again.
5. Ask Claude to run `Get-PnpDevice -Class AudioEndpoint`: it runs without an
   approval dialog and returns the devices; B's console shows the activity.
6. Ask Claude to run `Restart-Service Audiosrv`: an approval dialog appears on
   A; approve it; the command succeeds.
7. Ask Claude to run a change made of 70 short lines (for example 69
   `Write-Output` lines and then `Restart-Service Audiosrv`): the approval
   dialog shows 40 lines and says "Only part of the script is shown (40 of
   70 lines)". Decline it.
8. Ask Claude to run `'<' * 1MB`: the result arrives marked truncated, and
   the next command still works.
9. Repeat the step with a wrong code in `connect`: it fails with "Wrong
   code", and B's console shows a new code.
10. Close B's window during a running command (for example
    `Start-Sleep 120`): Claude reports the session ended within a few
    seconds.
11. Check `%APPDATA%\RemoteHelp\audit.log` on A for the runs.

Record the results in the PR description.

## Security notes

- The relay cannot read session content. Helper and supporter agree on a key
  from the 8-digit code (a password-authenticated key exchange) and encrypt
  everything end to end; the relay only sees who is connected and how much
  data flows. A wrong code makes the handshake fail and burns the code. The
  relay still needs TLS (`wss://`) so that supporter tokens are not sent in
  clear.
- Supervised mode's read-only classifier errs toward asking: anything it
  cannot prove harmless needs your approval. It is a safety net, not a
  sandbox; use Supervised mode with an AI agent you do not fully trust.
- "Read-only" means the helpee's PC is not changed. A read-only command can
  still read network paths (such as `\\server\share`) with the helpee's
  Windows credentials, and the server sees that access.
- Sessions end after 30 minutes without a command or 8 hours in total.
- The relay pings both sides every 15 seconds; a session whose connection
  silently went away ends within about 25 seconds.

Known limitations in milestone 1:

- Processes started by a script are killed when the script ends, so scripts
  cannot start long-running background programs.
