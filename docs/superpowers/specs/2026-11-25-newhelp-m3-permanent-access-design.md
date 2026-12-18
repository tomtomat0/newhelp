# NewHelp M3: install, permanent access and updates (design)

Date: 2026-11-25 · Status: approved by the owner to build unattended ("I say yes to everything", 2026-11-25 23:55); rulings marked *(Ruling)* are the builder's, for the owner to check.
Other builder calls (not costly if wrong): with several logged-in users, every session gets the tray icon and the console (active) session is the one captured; versions are `major.minor.patch` set by the build.
Builds on: `docs/superpowers/specs/2026-11-20-remote-support-design.md` (§3, §7.2, §7.3, §8), the M1 and M2 plans in `docs/superpowers/plans/`, and the follow-ups in `docs/superpowers/2026-11-20-m1-followups.md`.

## 1. Intent and why

The owner supports **clients who need continuous, unattended support**: a client has a problem while they are away from their PC, and this happens often. Today every session needs someone at the PC to start `helper.exe`, click Yes on the admin prompt, read out a code and click Allow. M3 removes that for clients who agree to it once: the supporter's agent reconnects to the PC by name, with nobody at the PC, and fixes the problem.

What success looks like: the client calls ("the printer stopped again, I'm not home"), the supporter tells the agent "connect to Müller office", and the agent is working on that PC within seconds. No code, no click on the client's side. The client can always see afterwards that someone was connected and what was done, and can switch permanent access off at any time.

## 2. Goals, non-goals, anti-goals

**Goals**
- **Install like a normal app**: `helper.exe` installs itself to Program Files with a Start menu entry and a working uninstall entry in "Apps & features" (spec §7.2).
- **Permanent access** (spec §7.3): set up once during a live session, after the client accepts a clear dialog. Afterwards the supporter reconnects with no one at the PC, including when nobody is logged in and after a restart.
- **Unattended screen view, if the client allowed it**: the setup dialog has a second, unticked tick box, "also allow screen view when I'm not there". (Owner's choice B.)
- **The client always finds out**: indicator while connected if someone is logged in; a summary at the next login if nobody was there; a visible tray icon whenever permanent access is on.
- **Automatic, signed updates** for installed helpers, because nobody is at the PC to click.
- Supervised and Auto mode work exactly as in M2, for permanent sessions too.

**Non-goals (M3)**
- Waking a PC that is asleep or switched off (needs router or BIOS setup). The PC must be on.
- More than one supporter per PC. A new pairing replaces the old one, after the client accepts it.
- Teams, shared supporter accounts, billing.
- Remote mouse and keyboard.
- Updating the one-time `helper.exe` (it is downloaded fresh each time).

**Anti-goals (a failure even if it works)**
- Hidden permanent access: a PC that can be reached with no visible sign on it, or a connection the client can't learn about afterwards.
- A client who can't switch it off without help.
- An update channel through which anyone but the owner can run code on clients' PCs.
- A relay that can connect to a client's PC, or read a session, on its own.
- A reconnect that needs anything from the client.

## 3. Constraints

- Everything from the main spec still holds: outbound WebSocket on 443 only, Windows 10 1809+ and 11, German and English for everything the client sees, no AI in the product, `helper.exe` ≤ 12 MB, no new Go modules unless unavoidable (and then justified), no cgo.
- A Windows service runs in session 0: it can't show windows, can't capture the screen, and sees the SYSTEM user's registry, not the client's (spec §10).
- A locked or logged-out PC only shows the login screen; capturing it from the user's session fails (M2 already reports an all-black frame as an error).
- Tests run without admin rights; anything that needs the service control manager or Program Files is covered by the manual smoke test.

## 4. Approaches considered (owner picked 1)

| | Approach | Trade-off | Verdict |
|---|---|---|---|
| **1** | **Windows service plus a small part in each user session.** The service starts with Windows, holds the relay connection and runs scripts; when someone logs in, the service starts the session part, which shows the indicator, captures screenshots and shows prompts and the summary. They talk over a local named pipe only they can use. | Most new code (service, local connection, starting a program in another session). Works with nobody logged in and after restarts. | **Chosen** |
| 2 | Scheduled task that starts today's elevated helper at login | Little new code, but the PC can't be reached while nobody is logged in or after a Windows Update restart: exactly when the client "can't get to their PC". | Rejected |
| 3 | Service only; start a short-lived capture program per screenshot | No resident indicator, so someone at the PC can't see a session: breaks the spec's anti-goal. | Rejected |

Builder's calls stated to the owner during brainstorming: `helper.exe` installs itself (no MSI or separate installer); updates come through the relay, signed with a key only the owner holds, checked on the PC before install.

## 5. Design

### 5.1 What runs where

One binary, `helper.exe`, with roles picked by command-line argument:

| Role | Runs as | Lifetime | Does |
|---|---|---|---|
| one-time helper (today's M2) | the user, elevated | until the window closes | unchanged |
| `service` | LocalSystem, session 0 | always, auto-start | relay connection for the paired supporter, runs scripts and file tools, activity log, updates |
| `agent` (session part) | the logged-in user, not elevated | started by the service in each interactive session, ends at logoff | tray icon, connected banner and End button, screen capture, screen-view prompts, summary at login, "turn off permanent access" |
| `install` / `uninstall` | elevated | short | sets up or removes everything (5.6) |

The service starts the session part with `WTSQueryUserToken` + `CreateProcessAsUser` for each active interactive session, and again on `WTS_SESSION_LOGON` (via service control notifications). If the session part dies, the service restarts it (with backoff).

**Local connection:** one named pipe per session, created by the service with a DACL that allows only SYSTEM and that session's user. The service accepts a client only if the client process is in the expected session and is the `helper.exe` from the install folder (checked with `GetNamedPipeClientProcessId` and the process image path). Messages are the same JSON envelope style as `proto`.

**Where scripts run in a permanent session:** in the service, as SYSTEM, inside a job object as today. That changes two things for the agent, and `connect` tells it so:
- `HKCU` and `$env:USERPROFILE` are SYSTEM's. The connect reply gives the logged-in user's name, SID and profile path, so the agent can use `Registry::HKEY_USERS\<SID>`.
- The reply also says whether someone is logged in, whether the screen is locked, and how long the PC has been idle, so the agent knows whether a screenshot can work and whether someone might be watching.

The one-time helper keeps running scripts elevated as the user, as in M2.

### 5.2 Setting up permanent access

1. During a live (code-based) session the agent calls `request_permanent_access(session, pc_name, note)`. `pc_name` is the supporter's label for the PC, such as "Müller office" (cut to 40 printable characters).
2. The supporter tool shows the human a confirmation in its own window: the agent can't turn permanent access on alone, just as it can't change modes.
3. The client sees a dialog in the helper window (German or English):
   > **Let Tom connect to this PC later, even when you're not here?**
   > Tom will be able to fix problems on this PC without you, also with changes made without asking first. You'll see an icon in the taskbar while this is on, and a summary of what was done. You can turn it off at any time.
   > [ ] Also allow screen view when I'm not there
   > [Allow] [Deny]: neither is the default button; Allow is enabled after 2 s.
4. On Allow: the helper installs itself (5.6) if it isn't installed, creates the device key, pairs with the supporter (5.3), starts the service, and reports success. The live session continues as before.
5. If a different supporter was already paired, the dialog says so ("This replaces access for Anna"), and the old pairing is removed.

### 5.3 Pairing, keys and the relay

- **Supporter key:** `supporter init` (and first use of an existing install) creates an Ed25519 key pair, stored in `%APPDATA%\NewHelp\` protected with DPAPI (current user). `supporter key export` / `supporter key import` move it to another supporter PC.
- **Device key:** the service creates an Ed25519 key pair at setup, stored under `%ProgramData%\NewHelp\` with the same protected DACL as `activity.log` (SYSTEM and Administrators only), plus DPAPI machine scope.
- **Exchange:** inside the already encrypted live session, helper and supporter swap public keys and a random 128-bit device ID. The supporter stores `{device ID, device public key, pc_name}`; the device stores `{supporter public key, supporter name}`. The code-based PAKE session already authenticates both sides, so no fingerprint checking by humans is needed.
- **Relay registration:** the supporter registers the device with its account token (`POST /v1/devices`: device ID, device public key, name). The relay stores the device under that account. The relay never gets a private key.
- **Device connection:** the service keeps a WebSocket to `GET /v1/device`, proving its identity by signing a relay challenge with the device key. The relay marks the device online, and closes the connection if the device isn't registered.
- **Reconnect:** the supporter asks `GET /v1/supporter?device=<id>` with its token; the relay checks the account owns the device and joins the two sockets as for a code channel. Then the two ends run an **authenticated key exchange with the pinned keys** (ephemeral X25519, each side signs the transcript with its long-term Ed25519 key, the other side checks it against the pinned key), and derive the same per-direction ChaCha20-Poly1305 keys `secure.Channel` uses today. A relay that swaps keys fails the signature check. This adds a second handshake to `internal/secure`; the sealed-message part is reused.
- **Listing:** `GET /v1/devices` (with token) returns the account's devices and whether each is online.
- **Removing:** the device deletes its pairing and asks the relay to forget it (a request signed with the device key). The supporter can also remove a device (`supporter devices remove`, and the relay deletes it with the token). Either side alone is enough to stop reconnects.
- Relay storage grows from `accounts.json` to accounts plus devices (device ID, public key, owning account, name, last seen). Same file handling as accounts today.

### 5.4 A permanent session

- Starts without any prompt on the PC (that is the point). **Mode:** as in M2, the supporter's human picks Supervised or Auto when connecting (`ChooseMode`, never the agent), and `set_mode` can still only make it stricter. The setup dialog tells the client that Tom may let changes run without approving each one (5.2). *(Builder-check ruling, owner to confirm: Auto is allowed for permanent sessions because the human supporter chooses it; cost if wrong: a third tick box at setup.)*
- **One session per PC, code-based or permanent.** Whoever connects first holds a lock only SYSTEM and Administrators can take (an exclusive open of a file in the protected `%ProgramData%\NewHelp` folder). A permanent reconnect while a code session runs is refused with "someone else is connected to this PC"; a one-time helper shows its code as usual but takes the lock only when a supporter joins that code; if a permanent session is running then, it refuses with "Tom is connected right now. Close NewHelp and start it again when that session has ended." (amended at plan review so a window left open never blocks unattended reconnects). The one-time helper keeps running scripts elevated as the user, as in M2, also on an installed PC. *(Ruling.)*
- **After the person at the PC clicks End session**, the next reconnect within 60 minutes needs their Allow on the PC (the M2 Allow prompt in the session part; no answer in 2 minutes means Deny) as long as someone is logged in. If nobody is logged in, or after 60 minutes, reconnects are unattended again. The End button's confirmation also offers "Turn off permanent access". The service keeps the time of the last client End. *(Ruling; cost if wrong: one state field and one prompt.)*
- **If someone is logged in**, the session part shows the M2 connected banner (top of the screen, "Tom is connected") plus the tray icon in its connected state, the activity list, and **End session**. Screen view in this case follows the tick box from setup, and the person at the PC can switch it off for this session; `request_screen_view` asks them as in M2.
- **If nobody is logged in, or the screen is locked**: screenshots fail with a clear error ("nobody is logged in" / "the screen is locked"). `request_screen_view` answers "nobody is at the PC" at once instead of waiting 2 minutes.
- **Screen view while away** means the tick box from setup; without it, `screenshot` fails with "screen view is off" as in M2.
- The M2 limits apply: 8 h per session, 30 min idle.
- One supporter session at a time per PC.
- Every action is written to `activity.log` as in M2, by the service.

### 5.5 What the client sees

- **Tray icon whenever permanent access is on**, connected or not. Tooltip: "NewHelp: Tom can connect to this PC." Its menu: "Show activity", "Turn off permanent access", "End session" (while connected). It can't be hidden by the product; Windows' own "hide in overflow" is fine.
- **Summary at the next login** after a session the client wasn't there for: a small window with start/end time, supporter name and the plain-language activity lines (the M2 `note` texts), with "OK" and "Turn off permanent access". "Wasn't there" means the summary is shown for every session that ended while the session part wasn't running or the screen was locked for most of it; the builder picks the exact rule, erring towards showing it.
- **Turning it off:** from the tray, the Start menu entry "NewHelp: Zugriff beenden / turn off access", or by uninstalling. Turning off stops and removes the service and the device key and asks the relay to forget the device. The helper stays installed as a normal app unless uninstalled.
- **Turning it off needs no admin rights.** Any user logged in at the PC can do it: the session part (or the Start menu entry, which runs `helper.exe agent --turn-off` in that user's session) asks the service over the pipe, and the service, running as SYSTEM, removes itself. Anyone at the PC counts, not only the person who accepted the setup: whoever sits at the PC is the client side. *(Builder-check ruling; cost if wrong: a family member can switch it off, and the supporter sets it up again next time.)* Uninstalling still needs admin rights, as for any program.

### 5.6 Install and uninstall

- `helper.exe install` (elevated): copies itself to `C:\Program Files\NewHelp\helper.exe`, adds a Start menu shortcut that runs the one-time helper, adds an "Apps & features" entry (`HKLM\...\Uninstall\NewHelp`) with a working uninstall. Installing alone grants nothing.
- The one-time helper window gets an "Install NewHelp on this PC" link. Permanent-access setup installs automatically.
- `helper.exe uninstall`: stops and deletes the service, removes the device key (and tells the relay), the shortcuts, the uninstall entry and the program folder. Keeps `activity.log` (the client's record). Because a running exe can't delete itself, uninstall copies itself to `%ProgramData%\NewHelp\uninstall-<random>.exe` (inside the protected data folder, never a user-writable path such as `%TEMP%`: amended during the build) and finishes from there; that copy is deleted at the next restart.
- The service is configured to restart on failure.

### 5.7 Updates

> Changed 2026-12-18 (owner's choice): programs update from GitHub releases, and the release key is a secret on GitHub, used by `.github/workflows/release.yml` after the owner's approval. See the README, "Updates".

- **Release key:** an Ed25519 key pair the owner creates once with a script (`scripts/release-key.ps1`). The private key stays with the owner, outside the repo; the public key is built into `helper.exe` (via `-ldflags`, like the relay address).
- **Publishing:** `scripts/build.ps1 -Release` signs a manifest `{version, sha256, size, url}`. The owner uploads the exe and manifest to the relay's update folder (`relay serve --updates <dir>`, served at `GET /v1/update/manifest` and `/v1/update/helper.exe`).
- **On the PC:** the service checks after start and every 6 hours, never during a session. It verifies the manifest signature against the built-in public key, refuses versions that aren't newer (no downgrade), downloads, checks size and SHA-256, keeps the previous exe, swaps, and restarts the service. If the new service doesn't connect to the relay within 2 minutes, the old exe is restored.
- The activity log records each update ("Updated NewHelp to 1.4.0").
- **Compatibility:** helpers and supporters will now run different versions. The `hello` message gets a version and a list of capabilities; the supporter only uses a feature the helper lists (this also closes the M2 follow-up about `cancel`).

### 5.8 Agent tools (supporter MCP)

- `request_permanent_access(session, pc_name, note)`: as in 5.2. Returns once the client answered (2 min timeout, cancellable like M2's screen view question).
- `list_devices()`: paired PCs with name, online or not, last seen.
- `connect(code)` also accepts a device name or ID: `connect("Müller office")`. The reply adds the 5.1 fields (logged-in user, SID, profile path, locked, idle) for permanent sessions.
- `list_sessions` unchanged. Removing a device is CLI-only (`supporter devices remove`): the human decides that, not the agent.
- The supporter CLI gets `supporter devices` (list/remove) and `supporter key export|import`.

### 5.9 Smaller items in M3

- **Classifier module path** (M1 follow-up): the elevated classifier must not load modules from folders a normal user can write to; it runs with a system-only `PSModulePath`.
- **Honest wording about screen view:** an admin script can always reach the screen (anything with admin rights can start a program in the user's session). The M2 follow-up "scripts that cannot read the desktop" is dropped as a goal; instead the setup dialog's text, the README and the supporter docs say plainly that screen view governs the screenshot tool, and that a supporter with admin access is trusted with the PC. Running scripts as SYSTEM in session 0 (5.1) does make casual screen access harder, which is enough.

### 5.10 Build order (two plans)

- **M3a: permanent access.** Install/uninstall; supporter and device keys; relay devices and device connection; the pinned-key handshake; service and session part with the named pipe; setup dialog; permanent session behaviour; tray, summary and turning off; agent tools; classifier path; smoke test in the README.
- **M3b: updates.** Release key, signed manifest, relay update folder, service update with rollback, version and capabilities in `hello`.

M3a is usable for testing on the owner's own PCs; M3b must land before the first real client is set up.

## 6. Security notes

- The relay can't connect to a device by itself: it doesn't hold the supporter's private key, and the device checks the signature. It can refuse service and it sees metadata (which device, when, how much data), as today.
- A stolen supporter token alone isn't enough to connect; a stolen supporter PC (key + token) is. `supporter devices remove` and the client's "turn off" both stop it.
- The device key and pairing are readable only by SYSTEM and Administrators. An admin on the client PC can already do anything there.
- The update public key is the trust root for every installed client. Losing the private key means no updates; leaking it means anyone can push code. The README says how to store it (offline, backed up).

## 7. Left to the builder

- Exact pipe message types, relay endpoint payloads, and the handshake transcript layout (follow the existing `proto` and `secure` style; document it in the code).
- Exact "wasn't there" rule for the summary (5.5), erring towards showing it.
- How the session part draws the banner and summary (reuse `internal/winui`).
- Retry and backoff values for the device connection (M1 values are a fine start).
- Test strategy: in-process fakes for the service control manager, the pipe and session launching; e2e tests for pairing, reconnect, removal, a swapped key and a bad update signature with a fake relay; manual smoke test for real install, service, restart, UAC, logged-out and locked PCs.
- Whether `request_permanent_access`'s human confirmation (5.2 step 2) reuses the approval dialog.
