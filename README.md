# NewHelp

[![Release](https://img.shields.io/github/v/release/tomtomat0/newhelp?style=flat-square&color=2563eb)](https://github.com/tomtomat0/newhelp/releases/latest)
[![Rust 1.97](https://img.shields.io/badge/Rust-1.97-b7410e?style=flat-square&logo=rust&logoColor=white)](Cargo.toml)
![Windows 10 1809+ and 11](https://img.shields.io/badge/Windows-10%20%7C%2011-0078D4?style=flat-square)
![Relay: Windows and Linux](https://img.shields.io/badge/relay-Windows%20%7C%20Linux-555555?style=flat-square)
[![MCP server](https://img.shields.io/badge/MCP-server-6b46c1?style=flat-square)](#supporter)
![Languages: German and English](https://img.shields.io/badge/UI-DE%20%7C%20EN-2e7d32?style=flat-square)
[![License: all rights reserved](https://img.shields.io/badge/license-all%20rights%20reserved-b91c1c?style=flat-square)](LICENSE)

AI-first remote support for Windows. A helpee runs `helper.exe` and reads an
8-digit code to the supporter; the supporter's AI agent (Claude Code, through
MCP) then runs PowerShell on the helpee's PC. Three programs:

- `relay` pairs helper and supporter over the internet. It only forwards
  encrypted bytes. In the same local network no relay is needed.
- `helper.exe` runs on the helpee's PC (needs administrator rights). It is a
  small window with the code, Allow/Deny buttons and a list of what the agent
  does.
- `supporter` is the MCP server for AI agents (`supporter mcp`) and a human
  shell (`supporter shell CODE`).

For clients who need support while they are away, `helper.exe` can also
install itself and, once the client allows it, keep **permanent access**: a
Windows service that lets the supporter's agent reconnect to the PC by name,
with nobody at the PC (see "Permanent access" below).

Build everything into `bin\` with `scripts\build.ps1` (see "Building" below).

## Quick start: in the same network, no setup

PCs in the same local network find each other. There is no relay, account,
token or configuration to set up, and it works without internet access:

1. On the PC that needs help, start `NewHelp.exe` and click **Get help now**.
2. On the supporter's PC, register the MCP server once and tell Claude the
   code ("connect to code 1234 5678"):

   ```powershell
   claude mcp add newhelp -- supporter mcp
   ```

   Without an agent: `supporter shell 12345678`. `supporter nearby` lists the
   PCs in the network that are waiting for help.
3. The person at the PC clicks **Allow**.

Every PC can be on either side. To build both programs yourself, double-click
`run.cmd` (or run `.\scripts\start-local.ps1`); it prints these steps.

What is different from a connection through the relay, and what to do if the
PCs don't find each other, is under "Local network" below. To help over the
internet, run a relay (next section).

## Owner: run the relay

```powershell
relay adduser --db accounts.json --name Tom     # prints the token once; keep it
relay serve   --db accounts.json --listen :8080
```

Accounts are read at start: restart `relay serve` after `adduser`. PCs with
permanent access are kept in `devices.json` next to `--db` (`--devices FILE`
puts it elsewhere): each PC's ID, public key, name, owning account and when
it was last seen, never a private key, and the IDs of the PCs you removed.
Keep a backup, and take the file along when you move the relay: without it no
PC with permanent access can be reached over the internet until you set that up
again with a code. In their local network they stay reachable. For TLS add
`--tls-cert cert.pem --tls-key key.pem` and use `wss://` / `https://` addresses
(strongly recommended on the internet). `relay-linux-amd64` is the same
relay for a Linux server: one static file for any x86-64 Linux.

### Building

You need [Rust](https://rustup.rs); rustup fetches the version in
`rust-toolchain.toml` by itself. The programs for Windows are built on Windows,
with the Visual Studio C++ build tools:

```powershell
$env:NEWHELP_RELAY = "wss://relay.example.com"   # baked into helper.exe
.\scripts\build.ps1
```

Output: `bin\relay.exe`, `bin\helper.exe`, `bin\NewHelp.exe` (a copy of
`helper.exe`: the file the client receives), `bin\supporter.exe`. Without
`NEWHELP_RELAY` the program works in the local network only, unless it is
started with `--relay URL`: clients you help over the internet should get a
build with the relay built in. If `NEWHELP_SIGN_CERT`
(and `NEWHELP_SIGN_PASS`) are set, `helper.exe` and `supporter.exe` are
signed with `signtool`. Only a certificate from a trusted code-signing
authority reduces SmartScreen warnings (planned for milestone 4); a
self-signed certificate does not avoid them.

The programs for Linux are built on Linux or in WSL, with a C compiler for musl
(Debian, Ubuntu: `apt install musl-tools`):

```bash
export NEWHELP_RELAY=wss://relay.example.com     # as on Windows
scripts/build-linux.sh
```

Output: `dist/NewHelp-linux-amd64` (the file the client receives),
`dist/supporter-linux-amd64`, `dist/relay-linux-amd64`. Each is one static file
that runs on any x86-64 Linux.

`cargo test --workspace` runs the tests, on Windows and on Linux. On Linux the
tests of the windows need Xvfb and are skipped without it:
`scripts/test-linux.sh` runs all tests and fails if it is missing (Debian,
Ubuntu: `apt install xvfb dbus-daemon fonts-dejavu-core desktop-file-utils`).
CI runs the tests on both systems for every push, and tries the built programs
on both: `scripts/smoke.ps1` installs and removes NewHelp on the Windows it runs
on (only for test PCs), `scripts/smoke.sh dist` in two containers that stand in
for Linux PCs (it needs Docker).

### GitHub releases

GitHub builds, signs and publishes them (`.github/workflows/release.yml`).
Push to `main`, then open **Actions > Release > Run workflow** and enter the
version, or run:

```powershell
gh workflow run release.yml -f version=1.4.0
```

The version must be higher than every earlier one. When the programs are
built, the run waits: open it, choose **Review deployments**, tick `release`
and click **Approve and deploy**. Only then does GitHub give it the release
key and publish. **Installed programs update themselves to what you
approve**, so approve only runs you started. You can edit the release text on
GitHub afterwards. A release you mark as pre-release updates nobody.

A release has these programs, and a signed manifest for each one that updates
itself:

| | Windows | Linux |
|---|---|---|
| Helper | `NewHelp.exe` | `NewHelp-linux-amd64` |
| Supporter | `supporter.exe` | `supporter-linux-amd64` |
| Relay | `relay.exe` | `relay-linux-amd64` |

A downloaded file can't be started on Linux until it is marked as a program:
`chmod +x NewHelp-linux-amd64`, or in the file manager under Properties. The
release text says so, too.

The files on GitHub have no relay address built in: anyone can download
them. They work in the local network as they are; over the internet they need
`--relay URL`. For your clients, build a copy with your relay, as above.

Before 0.9.0 the program was called RemoteHelp. Versions with the old name
are not compatible (different service, folders and protocol labels). On a
PC that has one, remove it first with its own uninstaller, then install
NewHelp and set up permanent access again. On the supporter PC, copy
`%APPDATA%\RemoteHelp` to `%APPDATA%\NewHelp` to keep the settings and the
supporter key (same Windows user on the same PC: the key file is protected
for that user, not for the folder name).

`THIRD_PARTY_NOTICES.txt` must go with every copy you hand out: the licences
of the bundled crates require it. Run `.\scripts\notices.ps1` when
`Cargo.lock` or the Rust version changes (on Linux with PowerShell 7:
`pwsh -File scripts/notices.ps1`; the result is the same). It covers the
programs for both systems.

### Updates

Installed programs update themselves to the newest GitHub release, but only
to files signed with your release key. The key is kept on GitHub, so your
GitHub account protects every installed PC, see "The release key".

| Program | Looks for a new version | Uses it |
|---|---|---|
| Installed, with permanent access | 2 minutes after the service starts, then every 6 hours, never during a session | at once, with rollback if it does not work |
| Installed, without permanent access | after its help window is closed | from the next start |
| `supporter` | 15 seconds after `supporter mcp` starts, then every 6 hours; or `supporter update` | from the next start of Claude Code |
| One-time helper (not installed), `relay` | never | give out, or install, the current one |

**The release key.** It was made once with `.\scripts\release-key.ps1`. The
secret half is only on GitHub, as a secret of the environment `release`:
nobody can read it there, and only the publish job on `main` gets it, after
your approval. The public half is in `release.pub` and is built into every
program.

- **Whoever controls your GitHub account can push any program to every
  installed PC**, with full rights there. Use two-factor sign-in (best a
  passkey or security key), and give nobody else write access to the repo.
  An access token with full rights to the repo, such as the one `gh` keeps on
  your PC, is as powerful: it can approve a release too. The approval stops
  accidents and releases you did not start, not someone who acts as you.
- **There is no other copy.** If the repo, the environment or the secret is
  deleted, nothing can be signed any more. Make a new key with
  `.\scripts\release-key.ps1 -Replace`; every PC then needs the new version
  installed by hand once.

**Your own builds** have the public key built in if they have a version, and
update themselves to GitHub releases:

```powershell
.\scripts\build.ps1 -Version 1.0.1
```

On Linux: `scripts/build-linux.sh --version 1.0.1`.

Without a version (developer builds), and in 0.9.0 and older, a program never
looks for updates: install a newer one by hand once.

**Through your relay, too.** PCs with permanent access ask GitHub first and
then their relay, and take the newer version. That is only needed for PCs
that cannot reach GitHub. They need a key of their own in a file
(`cargo run -p nhsign -- keygen --out DIR`), its public half in
`NEWHELP_RELEASE_PUB` for every build, and:

```powershell
$env:NEWHELP_RELEASE_KEY = "E:\NewHelp-release-key\release.key"
.\scripts\build.ps1 -Release -Version 1.0.1
```

This writes `bin\release\helper.exe` and `bin\release\manifest.json` (the
version, size and SHA-256 of that exact `helper.exe`, signed). Copy
**`helper.exe` first, then `manifest.json`** into the relay's update folder,
and run the relay with it: `relay serve ... --updates C:\relay\updates`
(served at `/v1/update/manifest` and `/v1/update/helper.exe`, no token
needed: they are signed and contain nothing secret). Replacing the two
files publishes the next version; no restart.

Linux PCs ask the same relay for two other files in that folder:
`helper-linux-amd64` and `manifest-linux.json` (served at
`/v1/update/helper-linux-amd64` and `/v1/update/manifest-linux.json`). This
writes them to `dist/release/`; copy `manifest-linux.json` last:

```bash
export NEWHELP_RELEASE_KEY=/media/usb/release.key
scripts/build-linux.sh --release --version 1.0.1
```

**On a PC with permanent access.** If a session runs, the service tries again
in 10 minutes. It installs a version only if the manifest's signature matches the built-in
key, the version is strictly newer than the running one, and the
downloaded file has the manifest's size and SHA-256 (checked again just
before it replaces the program). It keeps the previous program as
`helper.old.exe`, stops, and a watchdog started from `helper.old.exe`
replaces `C:\Program Files\NewHelp\helper.exe` in one step and starts the
service again. The client's activity log says "NewHelp auf 1.0.1
aktualisiert" ("Updated NewHelp to 1.0.1"), and Apps & features shows the
new version. `connect` shows the helper's `version`. Problems go to the
Application event log (source NewHelp), never to the client's log.

**Rollback.** If the new version does not reach the relay within 2 minutes
of starting (or does not start at all), the watchdog stops it, keeps it as
`helper.bad.exe`, puts the previous version back and starts it; the
activity log says "Update auf 1.0.2 fehlgeschlagen; NewHelp 1.0.1 wurde
wiederhergestellt", and that version (and anything older) is not tried
again: publish a higher one. If the relay does not answer the watchdog
either (the internet is down), the new version is not blamed: the watchdog
asks the relay right after the start and every 30 seconds while it waits,
waits up to 30 minutes while the relay does not answer, then puts the
previous version back without skipping the new one, which is tried again
after 6 hours at the earliest. A PC that can also be reached in its local
network keeps the new version once it has listened there for 20 minutes without
its relay, so an update settles even if the relay is gone for good. Once the
relay answers again after any of these checks failed (also an outage that ends
within the first 2 minutes), the new version gets 2 more minutes to reconnect before it
is blamed; no such extra time starts after the 30 minutes, so a relay that
keeps failing and answering again also ends with the previous version put
back without skipping the new one. Installing an older one-time `helper.exe` over a newer
auto-updated one keeps the newer program.

**Without the service.** The helper installed without permanent access and
`supporter.exe` make the same checks of signature, version and SHA-256, start
the new program once to see that it runs, and put it in place of their own
file; the previous one stays as `helper.old.exe` or `supporter.old.exe` until
a later check. There is no later rollback. `supporter.exe` must be in a
folder you can write to. `supporter mcp --no-update` switches its updates
off.

**On a Linux PC** it is the same with other names: the program is
`/opt/newhelp/bin/helper`, next to it are `helper.old` and `helper.bad`, and
problems go to the journal (`journalctl -t newhelp`). The helper without the
service and `supporter` keep no previous version there: the new file replaces
the old one in one step.

**PCs set up before updates existed** (M3a builds, version 0.0.0, no release
key) never update: reinstall them once by hand with a current `helper.exe`
(**Install on this PC** on its start screen, or `helper.exe install` as
administrator). Permanent access and the pairing stay.

## Supporter

1. Put `supporter.exe` somewhere on your `PATH`. On Linux: `supporter`, for
   example in `~/.local/bin` (a folder you can write to, so that it can update
   itself), marked as executable. Either kind of PC can help both kinds.
2. For the local network, go on with step 3: nothing has to be set up. To
   also help over the internet, save your relay and token (stored in
   `%APPDATA%\NewHelp\supporter.json`, on Linux
   `~/.config/newhelp/supporter.json`):

   ```powershell
   supporter init --relay wss://relay.example.com --token <token>
   ```

   This also creates your supporter key for permanent access
   (`supporter.key` in the same folder, protected for your Windows user; on
   Linux only its file permissions protect it)
   and shows its fingerprint. `supporter init --name Tom` sets the name that
   PCs in the local network show when you connect (without it: your user
   name on this PC). Over the relay they show the name of your account.

3. Register it with Claude Code:

   ```powershell
   claude mcp add newhelp -- supporter mcp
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

**On a Linux supporter PC** the dialogs and the live feed are windows as well.
Start Claude Code from a terminal window on the desktop, so that they find the
screen. The dialogs come up in front but leave the keyboard to the program you
are typing in: click one to answer it. Every button but the safe one is enabled
after 2 seconds, and Space presses a button only when you have not typed for a
second. Without a desktop (or, over `ssh -X`, without a font on the server),
`supporter shell` asks on its terminal. `supporter mcp` can't do that while
Claude Code uses the terminal: then every session is Supervised and every change
is refused, and the agent is told why.

**Trust boundary.** The mode and approvals are human decisions only as long
as the AI agent is confined to NewHelp's MCP tools. An agent that can run
shell commands or automate the desktop on the supporter PC could answer the
dialogs itself or read the relay token in `supporter.json`, so do not give
it that unattended. The approval hash binds which script runs, not who
approved it.

**Audit log.** Every request (scripts, file tools, screenshots, system info,
screen view requests, Stop, mode changes, and the cancel sent for a call the
agent gave up on) is recorded as one JSON line in
`%APPDATA%\NewHelp\audit.log`, on Linux `~/.config/newhelp/audit.log` (next
to `supporter.json`).

## Agent tools

The MCP server offers fourteen tools. Every tool except `connect`,
`list_nearby`, `list_sessions` and `list_devices` takes `session` (the ID from `connect`);
the tools that act on the PC also take an optional `note`.

- `connect`: connect with the helpee's 8-digit code, or by the name or ID of
  a PC with permanent access; returns the helpee's language (`lang`) and the
  language of the PC's scripts (`shell`: `powershell` or `bash`).
- `list_nearby`: the PCs in the local network that wait for help now (their
  names; the code still has to come from the person there).
- `request_permanent_access`: set up permanent access to the session's PC
  (see "Permanent access").
- `list_devices`: the PCs with permanent access: name, online, last seen, ID.
- `list_sessions`: list open sessions.
- `run_powershell`: run a Windows PowerShell 5.1 script as administrator;
  Supervised mode asks the supporter first unless the script is read-only.
  Windows PCs only.
- `run_shell`: the same for Linux PCs, with a bash script that runs as root.
  The wrong one of the two is refused before anyone is asked, with the name
  of the right one.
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

The file tools give up after 60 seconds, or 3 seconds after they are stopped,
when a drive does not answer (a network drive whose server is gone). A stopped
`write_file` replaces nothing, unless it was just doing that: then the answer
says that the file may still be written later.

`write_file` replaces the file in one step (temp file, then rename): ACLs and
attributes of an existing file are not kept, and a read-only target fails (use
`run_powershell` to clear the attribute first).

## Local network

This is on by default on both sides.

- **Finding each other.** The PC with a code window (or with permanent access)
  listens in its network; `supporter` asks the network for it with a broadcast
  and a multicast, and asks each address of a small network directly if those
  do not find it. It tries the local network first and then the relay, if one is
  set up, so the same code works either way. If the relay can't be reached, the
  helper still shows a code that works in the local network and keeps trying
  the relay.
- **The same protection.** The code, or the keys of permanent access, protect
  and encrypt the connection end to end, exactly as through the relay. A wrong
  code burns the code; a code from the relay still works there for the
  supporter who was told it. After five wrong codes from the local network the
  window's codes work through the relay only; without a relay the helpee is
  asked first, as after five wrong codes there. **Allow** is needed as always.
  `supporter` tries a code once in the local network. If a device there answers
  for the code but can't prove that it knows it, `supporter` names its address:
  if the window still shows the same code, that device may only pose as the PC.
- **The name is not checked.** Without a relay account nobody vouches for the
  supporter's name, so the window says that the name is not confirmed. Allow
  only the person who asked you for the code.
- **Permanent access** set up in the local network works there without a relay.
  To reach the PC over the internet as well, both sides need the relay.
- **Same network only.** Only PCs in the same subnet can connect; a guest Wi-Fi
  that isolates its devices blocks it. The helper opens the Windows firewall
  for itself (a rule for its own program and the local subnet, removed when a
  one-time helper closes; if that was not possible, the next start or the
  uninstall removes it); it needs administrator rights for that. The search
  uses UDP port 47821 (and 47822 for a code window on a PC that has permanent
  access), the connection a TCP port chosen by Windows. Firewalls
  of other makers may have to be told.
- **Switching it off.** `helper.exe --no-lan`, `supporter mcp --no-lan`,
  `supporter shell --no-lan CODE`: relay only. A helper started with it passes
  it on to what it installs: the Start menu entry and permanent access then use
  the relay only, too.

## Install NewHelp

NewHelp works without installing: the client receives `NewHelp.exe`
(built with `NEWHELP_RELAY` to be helped over the internet) and double-clicks it. The start screen asks
what to do: **Get help now** (German: **Jetzt Hilfe bekommen**) shows the
code window, **Install on this PC** (**Auf diesem PC installieren**) opens
the install wizard. Windows asks for administrator rights (UAC) only after
a click, not when the file opens (a PC that already runs it with
administrator rights, for example with UAC set to never notify, shows no prompt
and the same screens open in the same process). To keep NewHelp on the PC like a
normal program:

- On the start screen, click **Install on this PC**. The wizard says what
  will happen and where; **Install** then runs three steps (copy the
  program, add it to the Start menu, register it in Apps & features) and
  ends with **Open NewHelp**. The choice is on the start screen only
  when this copy is not the installed one.
- Or, from a prompt with administrator rights: `helper.exe install
  [--lang de|en] [--relay URL] [--no-lan]` (the same wizard).

Installing copies `helper.exe` to `C:\Program Files\NewHelp\`, adds the
Start menu entry **NewHelp** (it starts the one-time helper, as before)
and an entry under **Settings > Apps > Installed apps** ("Apps & features")
with a working uninstall. Installing alone gives nobody access. Setting up
permanent access installs automatically.

To remove it: uninstall **NewHelp** in Apps & features (Settings > Apps >
Installed apps), or run `helper.exe uninstall`. Both open the removal
wizard (run from a prompt that already has administrator rights, `helper.exe
uninstall` skips the wizard and ends with a dialog); **Remove** stops and deletes the
service, asks the relay to forget the PC, deletes the PC's key and pairing,
the Start menu entries, the Apps & features entry and the program folder.
`C:\ProgramData\NewHelp\activity.log` stays: it is the client's record.
A running program can't delete itself, so uninstall finishes from a copy,
`C:\ProgramData\NewHelp\uninstall-<random>.exe`, which is deleted at the
next restart.

## Permanent access

For clients who need help while they are away from their PC. It is set up
once, during a normal session with a code:

1. Tell the agent, for example "set up permanent access to this PC as
   Müller office". It calls `request_permanent_access(session, pc_name,
   note)`. `pc_name` is your label for the PC (at most 40 characters, unique
   among your PCs; a name you already use means the new pairing replaces
   that PC).
2. A dialog on your PC asks you to confirm. The agent can never turn
   permanent access on alone.
3. The client sees a question in the helper window: "Let Tom connect to this
   PC later, even when you're not here?", what that means, your note, an
   unticked box "Also allow screen view when I'm not there", and **Allow** /
   **Deny**. Neither is the default button, Allow is enabled after 2
   seconds, and no answer within 2 minutes is Deny. If another supporter had
   permanent access, it says "This replaces access for Anna".
4. On Allow, the helper installs itself (if it isn't installed), creates the
   PC's key and pairs it with your supporter key; the PC is registered at
   the relay and the NewHelp service starts. The session goes on as
   before.

A helper whose hello does not list `permanent_setup` is refused before
anyone is asked, with "this helper is too old for permanent access": an
older helper (its hello lists no capabilities), but also a current one
started with `--no-admin`, which can't set up permanent access. Set it up
from a current `helper.exe` running with administrator rights.

Afterwards:

- `list_devices` lists your PCs: name, online or offline, last seen, ID.
- `connect("Müller office")` (or the PC's ID) connects with nobody at the
  PC: no code, no click. You still choose Supervised or Auto in the mode
  dialog; the limits are the same (30 minutes without a command, 8 hours in
  total). `supporter shell "Müller office"` works too.
- `connect`'s reply always has the helper's `version` and `caps`, and the
  fields `permanent`, `locked`, `idle_sec` and `screen_away` (false and 0
  for a session with a code). For a PC with permanent access: `permanent:
  true`; `console_user` with the `name`, `sid` and `profile` of the user
  logged in at the console (left out if nobody is); `locked`; `idle_sec`
  (how long nobody has touched the PC, -1 if unknown); `screen_away` (the
  client allowed screen view while away).
- Scripts in a permanent session run in the service, as SYSTEM in session
  0, not as the logged-in user: `HKCU` and `$env:USERPROFILE` are SYSTEM's.
  Use `Registry::HKEY_USERS\<sid>` and the `profile` path from
  `console_user` for the user's own settings. The reply tells the agent so.
- Screenshots need someone logged in at an unlocked screen; otherwise they
  fail with "nobody is logged in" or "the screen is locked", and
  `request_screen_view` answers at once instead of waiting. Screen view
  follows the box the client ticked at setup; the person at the PC can
  switch it for the session, and `request_screen_view` asks them as with a
  code.
- **One session per PC.** While someone is connected with a code,
  connecting by name fails with "someone else is connected to this PC". A
  helper started during a permanent session still shows its code, but a
  supporter who joins that code is refused, and its window says "Tom is
  connected right now. Close NewHelp and start it again when that session
  has ended." The lock is the file `session.lock` in
  `%ProgramData%\NewHelp`. If it can't be taken although nobody else holds
  it (the folder is not safe to use, see the security notes, or the lock
  fails for another reason), every session is refused too, but not as
  "busy": the PC shows its general error and the agent is told what is
  wrong ("the NewHelp data folder on this PC is not safe to use" or "this
  PC could not check whether another session is running").
- **After the client clicks End session**, the next connect within 60
  minutes needs their Allow at the PC (no answer within 2 minutes is Deny),
  as long as someone is logged in. If the screen is locked during that hour
  (or the session part isn't running), nobody can answer, so the connect is
  refused at once ("The person at the PC did not allow the session"). With
  nobody logged in, or after 60 minutes, connects are unattended again.
- Removing a PC is your decision, not the agent's (it has no tool for it):
  `supporter devices remove "Müller office"` asks first, then the relay
  forgets the PC at once and ends a session with it. The PC keeps NewHelp
  installed, and its tray icon stays until the client turns permanent access
  off or uninstalls. The client can turn it off on their side too; either
  side alone stops reconnects. In the local network yours does so as soon as
  the PC hears it from the relay: at once if it is online there, else when it
  next is. (A relay from before the local network was supported tells only PCs
  that are online at that moment: update it.) A PC that never used the relay
  can't be told: it trusts your key until permanent access is turned off there.

### Your supporter key and paired PCs

- `supporter devices` lists your PCs; `supporter devices remove NAME|ID`
  removes one. A line marked "relay only" is an old registration the relay
  still lists (a PC that was replaced): remove it by its ID.
- `supporter key export FILE` writes your supporter key and the list of
  paired PCs to FILE, encrypted with a passphrase (at least 10 characters).
  On another supporter PC run `supporter key import FILE` first, then
  `supporter init --relay … --token …` (init keeps a key that is there and
  creates one only if there is none). If that PC already has its own key
  (because `supporter init` ran there before), the import is refused unless
  you add `--force`, which replaces that key and its list of paired PCs.
  Keep the export file safe: with it, its passphrase and your relay token,
  anyone can connect to your clients' PCs. Delete it once it is imported.
- A stolen relay token alone is not enough to connect to a PC; a stolen
  supporter PC (key and token) is, and in the PC's local network the key is
  enough. `supporter devices remove` (for a PC that uses the relay, once the
  PC has heard it from there) and the client's turn-off both stop it.

## Helpee instructions

### Deutsch

1. Laden Sie `NewHelp.exe` herunter, die Ihnen zugeschickt wurde.
2. Öffnen Sie die Datei mit einem Doppelklick. Erscheint die blaue Windows-Meldung („Der Computer
   wurde durch Windows geschützt"), klicken Sie auf **Weitere Informationen**
   und dann auf **Trotzdem ausführen**.
3. Klicken Sie im Startfenster auf **Jetzt Hilfe bekommen**. Bei der Frage
   „Möchten Sie zulassen, dass durch diese App Änderungen an Ihrem Gerät
   vorgenommen werden?“ klicken Sie auf **Ja**.
4. Im NewHelp-Fenster erscheint ein 8-stelliger Code. Lesen Sie ihn der
   Person vor, die Ihnen hilft.
5. Im Fenster erscheint die Frage, ob Sie den Zugriff erlauben. Wenn Sie die
   Person kennen, klicken Sie auf **Erlauben** (**Ablehnen** lehnt ab). Oben
   im Fenster steht dann „Verbunden“, und die Liste „Aktivität“ zeigt, was
   die Person auf Ihrem PC tut.
6. Bildschirmfotos über NewHelp gibt es nur, solange Sie die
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
`C:\ProgramData\NewHelp\activity.log` (mit Datum und Uhrzeit).

Um NewHelp fest auf dem PC zu behalten, klicken Sie im Fenster auf
**Auf diesem PC installieren** und folgen Sie den Schritten. Es steht dann im
Startmenü.

#### Dauerhafter Zugang

Soll Ihr Helfer Ihnen auch helfen können, wenn Sie nicht am PC sind, fragt
NewHelp während einer Sitzung: „Darf Tom sich später mit diesem PC
verbinden, auch wenn Sie nicht da sind?“ Lesen Sie den Text. Setzen Sie das
Häkchen **Bildschirmansicht auch erlauben, wenn ich nicht da bin** nur, wenn
Sie das möchten, und klicken Sie auf **Erlauben** oder **Ablehnen**.
NewHelp wird dann auf Ihrem PC installiert.

Solange der dauerhafte Zugang eingeschaltet ist:

- Unten rechts in der Taskleiste ist das NewHelp-Symbol (eventuell hinter
  dem kleinen Pfeil). Zeigen Sie darauf, steht dort „NewHelp: Tom kann
  sich mit diesem PC verbinden.“ Ein Klick öffnet das Menü: **Aktivität
  anzeigen**, **Dauerhaften Zugang ausschalten** und, während Tom verbunden
  ist, **Sitzung beenden**.
- Ist Tom verbunden, steht oben am Bildschirm „● Tom ist verbunden“ mit dem
  Knopf **Sitzung beenden**. Dort können Sie auch gleich den dauerhaften
  Zugang ausschalten. Haben Sie eine Sitzung beendet, muss Tom Sie in der
  folgenden Stunde fragen, bevor er sich wieder verbindet, solange jemand
  am PC angemeldet ist.
- War Tom verbunden, während Sie nicht da waren, zeigt NewHelp bei Ihrer
  nächsten Anmeldung eine Zusammenfassung („Während Sie nicht da waren“):
  wann, wer und was gemacht wurde, mit **OK** und **Dauerhaften Zugang
  ausschalten**.
- NewHelp hält sich selbst aktuell, auch wenn Sie nicht da sind. Unter
  **Aktivität anzeigen** steht dann zum Beispiel „NewHelp auf 1.0.1
  aktualisiert“.

**Ausschalten** (ohne Administratorrechte; das darf jeder am PC): im Menü
des Symbols **Dauerhaften Zugang ausschalten** oder im Startmenü
**NewHelp – Zugriff beenden**. Danach kann sich Tom nur noch mit einem
neuen Code verbinden, den Sie ihm vorlesen. NewHelp bleibt installiert.

**Ganz entfernen:** Einstellungen > Apps > Installierte Apps > NewHelp >
Deinstallieren (dafür braucht es Administratorrechte). Die Datei
`C:\ProgramData\NewHelp\activity.log` bleibt erhalten.

**Wichtig:** Im dauerhaften Zugang laufen Toms Befehle mit den höchsten
Rechten (als SYSTEM). Er kann damit auf dem PC alles tun. Die
Bildschirmansicht regelt nur die Bildschirmfotos von NewHelp. Erlauben
Sie den dauerhaften Zugang nur jemandem, dem Sie vertrauen.

### English

1. Download the `NewHelp.exe` you were sent.
2. Double-click it. If a blue Windows message ("Windows protected your PC") appears,
   click **More info** and then **Run anyway**.
3. On the start screen, click **Get help now**. When asked "Do you want to
   allow this app to make changes to your device?" click **Yes**.
4. An 8-digit code appears in the NewHelp window. Read it to the person
   who is helping you.
5. The window asks whether to allow access. If you know the person, click
   **Allow** (**Deny** declines). The top of the window then says
   "Connected", and the "Activity" list shows what the person does on your PC.
6. NewHelp's screenshots work only while you allow screen view: when the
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
`C:\ProgramData\NewHelp\activity.log` (with date and time).

To keep NewHelp on the PC, click **Install on this PC** on the start
screen and follow the steps. It is then in the Start menu.

#### Permanent access

If your supporter should be able to help when you are not at your PC,
NewHelp asks during a session: "Let Tom connect to this PC later, even
when you're not here?" Read the text. Tick **Also allow screen view when I'm
not there** only if you want that, then click **Allow** or **Deny**.
NewHelp is then installed on your PC.

While permanent access is on:

- The NewHelp icon is at the bottom right of the taskbar (maybe behind
  the small arrow). Point at it and it says "NewHelp: Tom can connect to
  this PC." A click opens its menu: **Show activity**, **Turn off permanent
  access** and, while Tom is connected, **End session**.
- While Tom is connected, the top of the screen says "● Tom is connected"
  with an **End session** button, which also lets you turn permanent access
  off. After you end a session, Tom must ask you for the next hour before he
  connects again, as long as someone is logged in to the PC.
- If Tom was connected while you were away, NewHelp shows a summary when
  you next log in ("While you were away"): when, who, and what was done,
  with **OK** and **Turn off permanent access**.
- NewHelp keeps itself up to date, also while you are away. **Show
  activity** then says, for example, "Updated NewHelp to 1.0.1".

**To turn it off** (no administrator rights needed; anyone at the PC may):
**Turn off permanent access** in the icon's menu, or **NewHelp – Turn off
access** in the Start menu. Tom can then connect only with a new code you
read to him. NewHelp stays installed.

**To remove it completely:** Settings > Apps > Installed apps > NewHelp >
Uninstall (needs administrator rights). The file
`C:\ProgramData\NewHelp\activity.log` stays.

**Important:** with permanent access, Tom's commands run with the highest
rights (as SYSTEM). With them he can do anything on the PC. Screen view only
governs NewHelp's screenshots. Only allow permanent access for someone
you trust.

## Manual smoke test: local network

Two Windows PCs in the same network, A (supporter) and B (helpee), with no
relay and no `supporter.json` on A.

1. On B, start a `NewHelp.exe` built without a relay, click **Jetzt Hilfe
   bekommen** and confirm UAC: the window shows a code and says that it works
   in the local network.
2. On A, `supporter nearby` lists B. `supporter shell <code>` connects; B's
   question says that the name is not confirmed. **Erlauben**, run `hostname`,
   then end the session.
3. The same from Claude Code. Set up permanent access to B, close the window
   on B, and connect by name.
4. Repeat steps 1 and 2 with the network on B set to "Public" in Windows, and
   with the roles swapped.
5. Close NewHelp on B: `Get-NetFirewallRule -DisplayName "NewHelp (one-time
   help)*"` finds nothing. The same after signing out of Windows with the code
   window open, and with two code windows open only the closed one's rule goes.

## Manual smoke test

Two Windows PCs: A (supporter, also runs the relay) and B (helpee, ideally a
German Windows). On A, Claude Code has the `newhelp` MCP server.

1. On A: `relay adduser --db accounts.json --name Tom`, then
   `relay serve --db accounts.json --listen :8080`. Allow port 8080 in the
   firewall.
2. On A: `supporter init --relay ws://<A-ip>:8080 --token <token>` and
   `claude mcp add newhelp -- supporter mcp`.
3. Copy `helper.exe` to B and run `helper.exe --relay ws://<A-ip>:8080`.
   The start screen appears (German on a German Windows): click **Jetzt
   Hilfe bekommen** and confirm the UAC prompt with Yes. The helper window
   shows an 8-digit code.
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
9. Ask Claude to write `C:\Users\Public\newhelp-test.txt`: the approval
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
12. On B, minimise the helper window and click the NewHelp icon in the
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
15. Check `%APPDATA%\NewHelp\audit.log` on A: one line per request,
    including the file tools, the screenshot (also the refused one), the
    Stop, the switch to Supervised and the cancel after Esc. On B, open
    `C:\ProgramData\NewHelp\activity.log`: the same lines as B's
    activity list, in German, with date and time and the start and end of
    each session.

Test without elevation: `helper.exe --no-admin` (screenshots then cannot see
elevated windows). The M1 console interface is still available as
`helper.exe --console` (no screen view there).

Record the results in the PR description.

## Manual smoke test: start screen, wizard and look (modern UI)

Screenshots of every window state (light, dark, high contrast, at 100 % and
200 % scaling) are in `docs/superpowers/ui-screenshots/`; `scripts\shots.ps1`
makes them again. They don't replace this check on real hardware. Use a build
with the relay built in (`NEWHELP_RELAY`), or add `--relay ws://<A-ip>:8080`
for a test build. PC B is the client, ideally with a standard user.

1. Double-click `NewHelp.exe` on B: the start screen appears with
   **Jetzt Hilfe bekommen** and **Auf diesem PC installieren**, and no UAC
   prompt. Click **Auf diesem PC installieren**, then **Installieren**: UAC
   appears only now. Cancel it once: the window stays, says administrator
   rights are needed, and a second click asks again. Confirm this time; the
   three steps run and **NewHelp ist installiert** appears. **NewHelp
   öffnen** starts the installed program.
2. UAC shows **NewHelp** as the program name, with "Unknown publisher"
   until the code-signing certificate of milestone 4.
3. Uninstall NewHelp in Apps & features: the removal wizard asks, then
   shows its steps and **NewHelp wurde entfernt**.
4. On the start screen click **Jetzt Hilfe bekommen**: the code window shows
   the code. Connect from A; the question, the activity list, the banner and
   the end confirmation all use the same look, and neither consent button is
   the default.
5. Repeat step 4 once in each of Windows light, dark and high contrast
   (Settings > Personalization > Colors, Contrast themes). Switch the theme
   while a window is open: it repaints at once. In high contrast every
   control keeps a visible border.
6. Narrator (Win+Ctrl+Enter): on the start screen and the code window, Tab
   through the window; every button and check box is announced by its name.
7. The NewHelp icon (not a generic one) shows in Explorer, the taskbar,
   the tray (idle and while connected), the Start menu and Apps & features.

## Manual smoke test: permanent access (M3a)

CI runs `scripts/smoke.ps1` on a real Windows Server for every push: a code
session, permanent access, connecting by name, turning it off and
uninstalling, all in the local network of one PC and with everything clicked
in the real windows. With `-Container IMAGE` it checks that two hosts find each
other through the firewall. It can't cover a whole session between two PCs,
several logged-in users, a standard user with UAC, locking the screen, and
restarts. The owner runs this on real hardware.

Setup: PC A (supporter, runs the relay) as in the M2 smoke test, steps 1
and 2; `relay serve` keeps PCs in `devices.json` next to `accounts.json`
(or `--devices FILE`), written at the first registration. PC B (client),
ideally a German Windows, with two local accounts: an administrator and a
**standard user** for the client. Log in to B as the standard user unless
a step says otherwise.

1. On B, run `helper.exe --relay ws://<A-ip>:8080`: the start screen
   appears and UAC does not (it asks only after a click). Click **Auf diesem
   PC installieren**, then **Installieren** on the wizard page; UAC asks for
   the administrator's password. "NewHelp ist installiert" appears;
   `C:\Program Files\NewHelp\helper.exe` exists, the Start menu has
   **NewHelp** (its target ends in `--relay "ws://<A-ip>:8080"`, since
   this build has no relay built in), and Apps & features lists NewHelp
   with its version.
   Start NewHelp from the Start menu: it shows the start screen without
   the install choice; **Jetzt Hilfe bekommen** is the one-time helper (UAC
   again).
2. Connect from Claude with the code. Ask Claude to set up permanent access
   as "Test B". On A, decline the confirmation once: Claude gets "The
   supporter did not confirm permanent access." and B is asked nothing.
   Ask again and confirm: B shows the question in German with Claude's
   note and the honest-wording line; neither button is the default,
   **Erlauben** is greyed out for about 2 seconds, and the screen view box
   is unticked. Click **Erlauben**. Claude reports success; `list_devices`
   shows "Test B" online (within about 15 seconds: the service may connect
   before Claude has registered it and then tries again every 15 seconds
   for the first 10 minutes), and `devices.json` now exists next to
   `accounts.json` on A. On B: the Start menu has **NewHelp – Zugriff
   beenden**, `services.msc` shows the NewHelp service running
   (automatic, Local System), and the tray icon says "NewHelp: Tom kann
   sich mit diesem PC verbinden." Check the English dialog once
   (`helper.exe --relay ws://<A-ip>:8080 --lang en` on B, or an English
   Windows): click **Deny** there; Claude gets "The helpee did not allow
   permanent access."
3. End the code session and close the window. Ask Claude to connect to
   "Test B": no prompt on B; the banner "● Tom ist verbunden" appears at
   the top and the tray icon shows the connection. The reply lists B's
   standard user in `console_user` (name, SID, profile) and `locked: false`.
   `whoami` says `nt authority\system`; reading
   `Registry::HKEY_USERS\<sid>\Control Panel\Desktop` shows the user's
   settings. A screenshot is refused ("screen view is off"); after
   `request_screen_view` and **Erlauben** on B it works. The tray menu's
   **Aktivität anzeigen** lists what was done.
4. During that session, start `helper.exe` on B again: it shows a code.
   Connect with it from Claude: refused ("Someone else is connected to this
   PC. Try again later."), and B's window says "Tom ist gerade verbunden.
   Schließen Sie NewHelp …".
5. End the session from Claude (not at B). Lock B (Win+L). Connect:
   `locked: true`; a screenshot fails with "the screen is locked",
   `request_screen_view` answers at once, and scripts still run. Run a few
   commands, end the session from Claude, and unlock B: the summary
   "Während Sie nicht da waren" shows the time, Tom and the activity lines;
   **OK** closes it.
6. Connect again. On B, click **Sitzung beenden** in the banner: the
   confirmation also offers to turn permanent access off; end only the
   session. Claude reports the session ended at the PC. Connect again
   within 60 minutes: B shows the Allow question; leave it for 2 minutes:
   Claude gets "The person at the PC did not allow the session (they ended
   a session less than an hour ago)." Lock B and connect: refused at once
   with the same text; unlock B. Connect again and click **Erlauben**: it
   works.
7. Restart B and do not log in. From A, connect once B has booted: it works,
   with no `console_user`; a screenshot fails with "nobody is logged in";
   `Get-Service NewHelp` runs. End the session. Log in to B: the tray
   icon is there and the summary of that session is shown.
8. As the standard user, open **NewHelp – Zugriff beenden** in the Start
   menu (it runs `helper.exe agent --turn-off` in that user's session): no
   UAC prompt; confirm. "Der dauerhafte Zugang ist ausgeschaltet."
   The tray icon goes, the service and the Start menu entry are gone,
   `list_devices` on A shows "Test B" as not registered, and connecting to
   it fails. `activity.log` has "Dauerhafter Zugang ausgeschaltet".
   Set it up again (step 2) and turn it off from the tray menu instead.
9. Set it up again, then on A run `supporter devices remove "Test B"`
   (confirm): connecting fails at once; B's tray icon stays until it is
   turned off there.
10. Set it up again, then uninstall NewHelp from Apps & features as the
    administrator: the service, both Start menu entries, the Apps & features
    entry and `C:\Program Files\NewHelp` are gone, `list_devices` on A
    shows "Test B" as not registered, and
    `C:\ProgramData\NewHelp\activity.log` is still there. After the next
    restart, no `uninstall-*.exe` is left in `C:\ProgramData\NewHelp`.
11. Move the supporter key: `supporter key export key.nhk` on A, then on a
    second supporter PC `supporter key import key.nhk` first and then
    `supporter init --relay ws://<A-ip>:8080 --token <token>` (on a PC that
    already has a key, the import needs `--force`).
    `supporter devices` there lists the PCs and connecting by name works.
    Delete `key.nhk`.

Record the results in the PR description.

## Manual smoke test: updates (M3b)

The tests (`crates/update`, `crates/service`) run the real
relay, download, signature checks, updater and watchdog, with fake files and
a fake service manager: they can't cover the service control manager, the
watchdog as a detached process, `MoveFileEx` in Program Files or the event
log. Setup as in the M3a smoke test (PC A relay and supporter, PC B client),
with a test key made by `cargo run -p nhsign -- keygen --out DIR` and
`NEWHELP_RELEASE_PUB` set for every build below. On A, make an empty
folder `C:\relay\updates` and run the relay with
`--updates C:\relay\updates`. While GitHub has a release that is newer than
the versions used here, B takes that one: block github.com on B first.

1. Build with `-Version 1.0.0` (keep a copy of this `helper.exe` for step
   6), install it on B and set up permanent access (M3a steps 1 and 2). `connect("Test B")` shows `version: "1.0.0"`. End
   the session.
2. Build `.\scripts\build.ps1 -Release -Version 1.0.1` and copy
   `bin\release\helper.exe`, then `bin\release\manifest.json`, to
   `C:\relay\updates`. On B, restart the NewHelp service
   (`Restart-Service NewHelp` as administrator). Within about 4 minutes:
   `connect("Test B")` shows `1.0.1`; `activity.log` has "NewHelp auf
   1.0.1 aktualisiert"; Apps & features shows 1.0.1;
   `C:\Program Files\NewHelp\helper.old.exe` is 1.0.0. End the session.
3. Make a broken 1.0.2: copy `bin\supporter.exe` to
   `C:\relay\updates\helper.exe`, then sign a manifest for it with
   `cargo run -p nhsign -- sign --key $env:NEWHELP_RELEASE_KEY --exe C:\relay\updates\helper.exe --version 1.0.2 --out C:\relay\updates\manifest.json`.
   Restart the service on B. Within about 4 minutes of the check (at most 6
   minutes after the restart): B runs 1.0.1 again (`connect` shows 1.0.1),
   `C:\Program Files\NewHelp\helper.bad.exe` is the renamed
   `supporter.exe`, `activity.log` has "Update auf 1.0.2 fehlgeschlagen;
   NewHelp 1.0.1 wurde wiederhergestellt", and the Application event log
   (source NewHelp) says why. Restart the service again and wait 3
   minutes: 1.0.2 is not tried again (no new `activity.log` line, still
   1.0.1).
4. Sign a manifest for 1.0.3 with another key (`cargo run -p nhsign -- keygen
   --out C:\tmp\otherkey`, then `nhsign sign` as in step 3 with
   `--key C:\tmp\otherkey\release.key --version 1.0.3`) and put it with its
   `helper.exe` in `C:\relay\updates`. Restart the service on B and wait 3
   minutes: nothing happens (still 1.0.1); the event log says the manifest
   signature is not valid. Delete `C:\tmp\otherkey`.
5. Publish a proper 1.0.3 with `-Release`. Restart the service on B and,
   within 2 minutes, connect to "Test B" and keep the session open for 5
   minutes: B does not update while connected. End the session: within
   about 15 minutes (the 10-minute retry and the swap) `connect` shows
   1.0.3 and `activity.log` has "NewHelp auf 1.0.3 aktualisiert".
6. Run the one-time `helper.exe` 1.0.0 from step 1 on B and click **Auf diesem
   PC installieren** on the start screen, then **Installieren**: the installed program stays 1.0.3 (Apps &
   features, `connect`).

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
- Screen view governs the `screenshot` tool only. A supporter with
  administrator access is trusted with the PC: in Auto mode (and in
  Supervised mode with any script you approve) scripts can do anything
  there, including capturing the screen (anything with administrator rights
  can start a program in the user's session) or ticking the screen view
  checkbox. With a code, scripts run as administrator in the helpee's
  desktop session; in a permanent session they run in the service as
  SYSTEM in session 0, which makes casual screen access harder but is no
  boundary. The setup dialog and the helpee instructions say so: allow only
  people you trust.
- Permanent access: the relay can't connect to a PC by itself. After the
  relay joins supporter and PC, both prove their long-term keys (pinned at
  setup, inside the code session) in a second handshake, so a relay that
  swaps keys fails it. The PC's key and pairing are in
  `%ProgramData%\NewHelp\device.json`, readable only by SYSTEM and
  Administrators and wrapped with DPAPI for the machine; the supporter's key
  is in `%APPDATA%\NewHelp\supporter.key`, wrapped with DPAPI for the
  user. Anyone at the PC can turn permanent access off without
  administrator rights; while it is on, every logged-in session has the
  tray icon, a connected session shows the banner, and sessions the client
  may have missed get a summary at the next login.
- The service talks to each session's tray part over a named pipe whose
  name it makes up each time it serves the session
  (`\\.\pipe\NewHelp.<session ID>.<32 random hex digits>`), so another
  user can't take the name before the session exists. The service makes
  the pipe's first instance (never joining one someone else made; if that
  fails it makes up a new name), passes the name to the tray part on its
  command line (`helper.exe agent --pipe NAME`) and publishes it for the
  Start menu turn-off in `HKLM\SOFTWARE\NewHelp\Pipes` (a value per
  session; only SYSTEM and Administrators can change the key, Users can
  read it; removed when the service stops). The part still accepts the
  server only if it is the NewHelp service's process. If it can't reach
  the service although the service is installed, it still shows a tray
  icon, "NewHelp: permanent access may be on; the connection to the
  service failed.", whose menu explains what that means and offers turning
  off; it keeps trying and becomes the normal icon once the service
  answers. The turn-off then says what failed instead of "not responding".
- Updates: the PC installs only a program whose manifest is signed by
  the release key built into it (Ed25519; the signature is checked before
  anything in the manifest is used), whose version is strictly newer than
  the running one and not one that failed before, and whose size and
  SHA-256 match the manifest (checked after the download and again just
  before the swap). GitHub or a relay can withhold updates but not change
  them or bring back an older version. The downloaded and kept programs
  (`helper.new.exe`, `helper.old.exe`, `helper.bad.exe`) are in
  `C:\Program Files\NewHelp`, the update state (`update.json`) in the
  protected data folder: a standard user can change neither. The
  `update-watch` step runs only as SYSTEM from the program folder. The
  release key is a secret on GitHub: whoever controls the owner's GitHub
  account can push a program to every installed PC.
- The helper keeps the helpee's own record of each session, in plain
  language and their language, in `%ProgramData%\NewHelp\activity.log`
  (rotated to `activity.log.1` at 1 MB). Users can read the folder; only
  SYSTEM and Administrators can change it; what the helper and the service
  make there is owned by Administrators (set explicitly, whatever the
  "default owner" policy says). A log file that is a link or has another
  owner is not used: nothing is logged for that run. A `NewHelp` folder
  that is a link or is owned by someone else (a standard user can make one
  before NewHelp ever runs) is not used either, and since it also holds
  the session lock, the helper and the service then refuse every session
  (fail closed) instead of running one without the lock: the PC shows the
  general error and the agent is told that the data folder is not safe to
  use. An administrator must delete the folder (permanent access, if it was
  set up, then has to be set up again). The folder is `ProgramData` on the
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

- Local network: a PC that waits for help answers searches from its own
  subnet with its computer name and the first four digits of its code (which
  only tell sessions apart; the last four are the secret and are never sent).
  PCs with permanent access answer only a search that already knows them (the
  search carries a hash, not the PC's ID, and so does the connection). Peers
  outside the subnet are refused. Anyone in the network can try a code, but one
  wrong try burns it there, and connecting still needs **Allow** or the pinned key. Anyone can also pose
  as the PC towards the supporter, but gets one guess at the last four digits:
  `supporter` makes one handshake with each code in the local network, also if
  it is told to connect with the same code again while it runs.

Known limitations:

- Processes started by a script are killed when the script ends, so scripts
  cannot start long-running background programs. On Linux they first get up to
  2 seconds to finish. Services restarted with `systemctl` stay; on a Linux PC
  without systemd, where init scripts start the services themselves, a program
  that has detached itself like a daemon (its own session, none of the script's
  input or output) stays too, unless the script was stopped or timed out.

## License

All rights reserved, see [LICENSE](LICENSE). Bundled third-party software keeps
its own licences: [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt).
