# RemoteHelp

AI-first remote support for Windows. A helpee runs `helper.exe` and reads an
8-digit code to the supporter; the supporter's AI agent (Claude Code, through
MCP) then runs PowerShell on the helpee's PC. Three programs:

- `relay` pairs helper and supporter. It only forwards encrypted bytes.
- `helper.exe` runs on the helpee's PC (needs administrator rights). It is a
  small window with the code, Allow/Deny buttons and a list of what the agent
  does.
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
   Claude: "connect to code 1234 5678" (tools: see "Agent tools" below).
   Without an agent: `supporter shell CODE`.

**Modes.** When a session starts, a dialog on your PC asks for the mode.
*Supervised* (default, recommended): scripts the helper classifies as
read-only run at once; anything that may change the PC needs your approval in
a dialog showing the script and the reason (the default button is No).
*Auto*: everything runs without asking you. In both modes the helpee must
first allow the session in the helper window (Allow/Erlauben button), and
can end it at any time with End session or by closing the window.

**Live feed.** While an agent is connected, `supporter mcp` shows a window
with one line per thing the agent does, as it happens. Its buttons act on the
session of the selected line (or, with no line selected, the only open one;
a selected line of an ended session acts on nothing): *Stop current command*
cancels the running request and kills the script's process tree (the agent
gets "stopped"); *Require approval (Supervised)* switches an Auto session to
Supervised; *End session* disconnects. This is how you supervise an Auto
session. Closing the window only minimises it, so the buttons stay at hand;
the next session to connect shows it again. `supporter mcp --no-window`
leaves it out.

**Calls the agent gives up on.** If the agent stops waiting for a tool call
(for example Esc in Claude Code), the helper is told to cancel that request:
a question to the helpee closes, a script is stopped, and the next tool call
does not have to wait for it. An approval dialog also closes (declining)
when its session ends.

**Approvals.** Approval dialogs only appear on your PC. The dialog is a
scrollable, read-only text with the whole script (or, for `write_file`, the
destination first and a preview of the content). Invisible and look-alike
characters are escaped. Approve is enabled after 2 seconds; Decline is the
default, and Esc or closing the dialog declines. If a dialog cannot be shown,
the change is declined.

**Trust boundary.** The mode and approvals are human decisions only as long
as the AI agent is confined to RemoteHelp's MCP tools. An agent that can run
shell commands or automate the desktop on the supporter PC could answer the
dialogs itself or read the relay token in `supporter.json`, so do not give
it that unattended. The approval hash binds which script runs, not who
approved it.

**Audit log.** Every request (scripts, file tools, screenshots, system info,
screen view requests, Stop, mode changes, and the cancel sent for a call the
agent gave up on) is recorded as one JSON line in
`%APPDATA%\RemoteHelp\audit.log` (next to `supporter.json`).

## Agent tools

The MCP server offers ten tools. Every tool except `connect` and
`list_sessions` takes `session` (the ID from `connect`); all of them except
`end_session` also take an optional `note`.

- `connect`: connect with the helpee's 8-digit code; returns the helpee's
  language (`lang`).
- `list_sessions`: list open sessions.
- `run_powershell`: run a Windows PowerShell 5.1 script as administrator;
  Supervised mode asks the supporter first unless the script is read-only.
- `read_file`: read a file (64 KiB per call unless `max_bytes` asks for more,
  up to 1 MiB; `offset` for the rest); no approval.
- `list_dir`: list a folder (up to 2000 entries); no approval.
- `write_file`: create or replace a file (up to 2 MiB, utf-8 or base64,
  parent folder must exist); in Supervised mode always needs approval.
- `screenshot`: JPEG of the whole screen (all monitors, longer side at most
  1568 px); works only while the helpee has screen view on.
- `system_info`: one JSON object about the PC (Windows, hardware, disks,
  network, problem devices, Defender); no approval.
- `request_screen_view`: ask the helpee to switch screen view on; the helpee
  sees your note as the reason. Waits for their answer; a question left
  unanswered closes after 2 minutes (screen view stays off).
- `end_session`: disconnect.

**`note`.** Pass a short note in plain words, in the helpee's language
(`connect` says which). The helpee's activity list shows it instead of
technical details, so they know why you are doing something. It is
user-facing text: no commands, no jargon.

`write_file` replaces the file in one step (temp file, then rename): ACLs and
attributes of an existing file are not kept, and a read-only target fails (use
`run_powershell` to clear the attribute first).

## Helpee instructions

### Deutsch

1. Laden Sie `helper.exe` herunter, die Ihnen zugeschickt wurde.
2. Öffnen Sie die Datei. Erscheint die blaue Windows-Meldung („Der Computer
   wurde durch Windows geschützt"), klicken Sie auf **Weitere Informationen**
   und dann auf **Trotzdem ausführen**.
3. Bei der Frage „Möchten Sie zulassen, dass durch diese App Änderungen an
   Ihrem Gerät vorgenommen werden?" klicken Sie auf **Ja**.
4. Im RemoteHelp-Fenster erscheint ein 8-stelliger Code. Lesen Sie ihn der
   Person vor, die Ihnen hilft.
5. Im Fenster erscheint die Frage, ob Sie den Zugriff erlauben. Wenn Sie die
   Person kennen, klicken Sie auf **Erlauben** (**Ablehnen** lehnt ab). Oben
   im Fenster steht dann „Verbunden“, und die Liste „Aktivität“ zeigt, was
   die Person auf Ihrem PC tut.
6. Bildschirmfotos über RemoteHelp gibt es nur, solange Sie die
   Bildschirmansicht erlauben. Wenn die Person danach fragt, klicken Sie auf
   **Erlauben** oder **Ablehnen**. Mit dem Häkchen **Bildschirmansicht
   erlauben** können Sie sie jederzeit ein- und ausschalten.

   **Wichtig:** Die Person kann auf Ihrem PC Befehle mit Administratorrechten
   ausführen. Damit kann sie dort alles tun, auch Ihren Bildschirm sehen –
   im automatischen Modus („automatisch – Änderungen ohne Rückfrage“) sogar,
   ohne Sie zu fragen. Erlauben Sie die Verbindung nur Menschen, denen Sie
   vertrauen.
7. Zum Beenden klicken Sie auf **Sitzung beenden** oder schließen Sie das
   Fenster.

Meldet das Fenster, dass mehrere Verbindungsversuche fehlgeschlagen sind,
klicken Sie auf **Neuer Code**.

Was während einer Sitzung getan wurde, steht auch später noch in der Datei
`C:\ProgramData\RemoteHelp\activity.log` (mit Datum und Uhrzeit).

### English

1. Download the `helper.exe` you were sent.
2. Open it. If a blue Windows message ("Windows protected your PC") appears,
   click **More info** and then **Run anyway**.
3. When asked "Do you want to allow this app to make changes to your device?"
   click **Yes**.
4. An 8-digit code appears in the RemoteHelp window. Read it to the person
   who is helping you.
5. The window asks whether to allow access. If you know the person, click
   **Allow** (**Deny** declines). The top of the window then says
   "Connected", and the "Activity" list shows what the person does on your PC.
6. RemoteHelp's screenshots work only while you allow screen view: when the
   person asks, click **Allow** or **Deny**. The **Allow screen view**
   checkbox switches it on and off at any time.

   **Important:** the person can run commands on your PC with administrator
   rights. With them they can do anything there, including seeing your
   screen – in automatic mode ("automatic – changes without asking") even
   without asking you. Only allow people you trust.
7. To stop, click **End session** or close the window.

If the window says that several connection attempts failed, click
**New code**.

What was done during a session stays in the file
`C:\ProgramData\RemoteHelp\activity.log` (with date and time).

## Manual smoke test

Two Windows PCs: A (supporter, also runs the relay) and B (helpee, ideally a
German Windows). On A, Claude Code has the `remotehelp` MCP server.

1. On A: `relay adduser --db accounts.json --name Tom`, then
   `relay serve --db accounts.json --listen :8080`. Allow port 8080 in the
   firewall.
2. On A: `supporter init --relay ws://<A-ip>:8080 --token <token>` and
   `claude mcp add remotehelp -- supporter mcp`.
3. Copy `helper.exe` to B and run `helper.exe --relay ws://<A-ip>:8080`.
   Confirm the UAC prompt with Yes. The helper window shows an 8-digit code,
   in German on a German Windows.
4. In Claude Code on A: connect with that code. Choose Supervised in the mode
   dialog. On B, the window asks to allow access (German: **Erlauben** /
   **Ablehnen**); neither button is the default, so Enter alone does
   nothing. Click **Erlauben**: the banner turns green and says "Verbunden".
   On A the activity window opens.
5. Ask Claude to read `C:\Windows\win.ini` and to run
   `Get-PnpDevice -Class AudioEndpoint`: both run without an approval
   dialog; B's activity list shows each, with Claude's note.
6. Ask Claude to run `Restart-Service Audiosrv`: an approval dialog appears on
   A with the whole script in a scrollable text. Approve is disabled for
   about 2 seconds; Esc declines. Approve it; the command succeeds.
7. Ask Claude to run a change made of 70 short lines (for example 69
   `Write-Output` lines and then `Restart-Service Audiosrv`): the dialog
   shows all lines and scrolls. Decline it.
8. Ask Claude for a screenshot: it is refused because screen view is off.
   Ask Claude to request screen view: B shows a question (**Erlauben** /
   **Ablehnen**) with Claude's note as the reason; **Erlauben** is greyed
   out for about a second. Click **Erlauben**. The screenshot now works and
   shows B's whole desktop. Lock B (Win+L) and ask for a screenshot: it
   fails with "the screen is black (locked, minimised remote session or
   secure desktop)" (or "the desktop could not be read"); unlock B. On B,
   clear the **Bildschirmansicht erlauben** checkbox: the next screenshot is
   refused again.
   Ask Claude to request screen view once more and press Esc in Claude Code
   while B shows the question: the question on B closes within a second or
   two, and the next tool call (for example reading `C:\Windows\win.ini`)
   is answered at once.
9. Ask Claude to write `C:\Users\Public\remotehelp-test.txt`: the approval
   dialog on A shows the destination first, then a preview. Approve it, then
   ask Claude to read the file back.
10. Ask Claude to run `Start-Sleep 120`. In the activity window on A select
    that line and click **Stop current command**: Claude gets "stopped" at
    once and B's list shows the stop. Close the activity window: it is
    minimised to the taskbar, not gone.
11. End the session (**End session** in the activity window), connect again
    with the new code, and choose Auto. Ask Claude to run a change (for example
    `Restart-Service Audiosrv`): it runs without a dialog. Click **Require
    approval (Supervised)** in the activity window; the same request now asks
    for approval.
12. On B, minimise the helper window and click the RemoteHelp icon in the
    notification area: the (elevated) window comes back. Restart Windows
    Explorer (Task Manager, *Windows Explorer*, *Restart*): the tray icon
    comes back too.
    On B, click **Sitzung beenden** (End session): Claude reports the session
    ended within a few seconds. Connect again, start `Start-Sleep 120`, and
    close B's window instead: Claude reports the session ended within a few
    seconds, and the helper process is gone.
13. Ask Claude to run `'<' * 1MB`: the result arrives marked truncated, and
    the next command still works.
14. Connect with a wrong code: it fails with "Wrong code", and B's window
    shows a new code.
15. Check `%APPDATA%\RemoteHelp\audit.log` on A: one line per request,
    including the file tools, the screenshot (also the refused one), the
    Stop, the switch to Supervised and the cancel after Esc. On B, open
    `C:\ProgramData\RemoteHelp\activity.log`: the same lines as B's
    activity list, in German, with date and time and the start and end of
    each session.

Test without elevation: `helper.exe --no-admin` (screenshots then cannot see
elevated windows). The M1 console interface is still available as
`helper.exe --console` (no screen view there).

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
- Screen view is off by default and only the helpee can switch it on: the
  agent can ask (`request_screen_view`), the helpee answers in their window and
  can clear the checkbox at any time. A screenshot is refused while it is
  off. A screenshot shows everything on screen, including passwords on
  display, and goes to the agent's model provider.
- Screen view governs the `screenshot` tool only. Scripts run as
  administrator in the helpee's desktop session, so in Auto mode (and in
  Supervised mode with any script you approve) the supporter's tools can do
  anything on the PC, including capturing the screen or ticking the screen
  view checkbox. The helpee instructions say so: allow only people you
  trust. Running scripts where they cannot read the desktop is planned for
  M3.
- The helper keeps the helpee's own record of each session, in plain
  language and their language, in `%ProgramData%\RemoteHelp\activity.log`
  (rotated to `activity.log.1` at 1 MB). Users can read the folder; only
  SYSTEM and Administrators can change it. A `RemoteHelp` folder that is a
  link or is owned by someone else, or a log file that is a link, is not
  used: nothing is logged for that run. The folder is `ProgramData` on the
  drive Windows is installed on (never taken from environment variables)
  and stays open, so it cannot be moved, while the helper runs. Lines are
  written in the background: if writing is held up, lines are dropped
  rather than the session waiting, and a line says how many. Before the
  helper exits it waits up to 2 seconds for the last lines. Without
  administrator rights (`--no-admin`) no log is kept.
- File tools take full local paths only (such as `C:\Users\Public\a.txt`).
  Relative paths, UNC paths (`\\server\share`), device paths
  (`\\?\...`), alternate data streams and reserved device names are
  refused. A mapped drive letter, or a link that points to a network path, is
  not recognised and can reach a share; the elevated helper usually does not
  have the user's drive mappings. `write_file` needs approval in Supervised
  mode.
- *Stop current command* kills the script's whole process tree, not just
  PowerShell.
- Sessions end after 30 minutes without a command or 8 hours in total.
- The relay pings both sides every 15 seconds; a session whose connection
  silently went away ends within about 25 seconds.

Known limitations:

- Processes started by a script are killed when the script ends, so scripts
  cannot start long-running background programs.
