# RemoteHelp M1 — follow-ups and decisions

Milestone 1 (core session) is complete: relay, encrypted channel, helper.exe, supporter + MCP, e2e tests, build script, README. All items below are known, reviewed, and deliberately left for later milestones. Nothing here blocks M1, except the owner's manual smoke test.

## Before M1 counts as done
Note: the README's M2 smoke test replaces the M1 console smoke test described here (it covers the same checks with the helper window).
- [ ] Owner runs the manual two-PC smoke test in README.md ("Manual smoke test"), including a 70-line approval, typing `ja` at the Allow prompt, a 1 MiB output, and closing the helper window mid-command. Also check Claude Code's MCP tool-call timeout against the 2-minute Allow wait and long approvals.

## Before M2 counts as done
- [ ] Owner runs the README smoke test ("Manual smoke test", rewritten for M2: helper window, approval dialog, screen view, file tools, live feed with Stop, Require approval, End session, closing the window mid-command, audit.log). Also check Claude Code's MCP tool-call timeout against long approvals and `request_screen_view` waits.

## Before M3a counts as done
- [ ] Owner runs the README smoke test "Manual smoke test: permanent access (M3a)" on real hardware: install link and `helper.exe install`, the setup dialog in German and English, a standard-user client account, the service after a restart with nobody logged in, a locked screen, the banner and tray while logged in, End at the PC and the Allow prompt within 60 minutes (no answer = Deny), the summary at the next login, turning off from the Start menu as a standard user and from the tray, `supporter devices remove`, uninstall (program folder gone, `activity.log` kept, no `uninstall-*.exe` left after a restart), `supporter key export/import`, and `relay serve` with `devices.json`.
- [ ] Owner checks the rulings marked for the owner in the M3 design (Auto in permanent sessions, one session per PC, the 60-minute Allow after a client End, anyone at the PC may turn off) and the new German and English texts flagged in the M3a follow-ups below.

## Before M3b counts as done
- [ ] Owner makes the release key (`scripts\release-key.ps1`), keeps it on two offline USB sticks, sets `REMOTEHELP_RELEASE_PUB` for every build, and runs the README smoke test "Manual smoke test: updates (M3b)" on real hardware: an update within about 4 minutes of a service restart (activity log line, Apps & features version, `connect` shows the version), the broken 1.0.2 rolled back with `helper.bad.exe` and not tried again, a manifest signed with another key ignored, no update while a session runs, and an older one-time helper not replacing a newer installed one.
- [ ] Owner reinstalls every M3a-installed PC once by hand with a current `helper.exe` (M3a builds have no release key and never update).
- [ ] Owner checks the M3b rulings below (30-minute wait while the relay is down; no `caps` = the M2 set) and the new German texts ("RemoteHelp auf %s aktualisiert", "Update auf %s fehlgeschlagen; RemoteHelp %s wurde wiederhergestellt").

## M2 (helper window, screen view, file tools)
Items marked "M2:" were resolved in milestone 2; what M2 left open is under "M2 follow-ups" below.
- ~~Approval UI: replace MessageBox with a scrollable read-only dialog with delayed-enable buttons.~~ M2: scrollable dialog, whole script, Approve after 2 s, Decline default. Still open: escape remaining invisible characters (Mn variation selectors, U+2800, private use); account for display width.
- Approval proof: a separate approval channel the agent process cannot drive (M1's SHA-256 binds *which* script, not *who* approved; see README trust boundary).
- Processes started by scripts die when the script ends (job kill-on-close); agent can't leave apps/Settings open for the helpee. Needs breakaway for deliberate launches.
- ~~Live command feed / stop control for the human in MCP mode (spec §7.5 Auto mode).~~ M2: live feed window with Stop current command, Require approval and End session.
- Helper: expired code says "That code didn't work" (onCode has no reason); English error text in German UI; invalid `--lang` English-only. ~~AskAllow not cancellable; window close during AskAllow sends no `end`.~~ M2: Allow prompt is cancellable and closing the window during it ends the session.
- Supporter: audit write errors ignored, no pre-send audit line, cancelled runs logged without outcome; `Manager.Get` forgets ended sessions inconsistently; `ConfigPath` can be relative; `End` with cancelled ctx drops the end frame.
- MCP: ~~`isUnknown` string-prefix contract → sentinel error; `end_session` should map ErrSessionEnded~~ (M2: both done); output duplicated in text + structured content; test gaps (approve=true, helper drop, denied, wrong code, timeout forwarding).
- Helper session: nil Exec/Classify/UI panics (guard or doc); busy/invalid runs reset the idle timer; helper never pings (only the relay does).
- Supervised-mode product decisions: read-only commands can reach UNC paths with the helpee's credentials; `Test-Connection -Source/-Credential` authenticates to another host (deny `^Source$`); sensitive read-only data reaches the agent's model provider.

## M2 follow-ups
Built in milestone 2 and reviewed; each item is deliberately left open, with what it costs.

### Helper
- Console `AskAllow` (`--console`) leaves one pending read after a cancelled prompt: the helpee presses Enter once more.
- Peak memory of a screenshot on three 4K monitors is about 200 MB (full-size capture before scaling): possible out-of-memory on a small PC.
- The "Changed file" activity line is logged before the write finishes: it can show a write that then failed (errs toward disclosure).
- Mapped network drive letters and links to UNC paths pass `checkPath`: a read-only file tool can reach a share the helpee mapped system-wide (an elevated token usually lacks user drive mappings).
- `system_info`: gateway/DNS lists include IPv6; `uptime_hours` is misleading with Windows Fast Startup; the real-PowerShell test does not assert array types; `ActSystemInfo` is logged after the run.
- ~~`system_info`: the 4 s timeout per CIM query can drop sections on a slow PC; plan: 10 to 12 s per call and an overall budget of about 40 s (Stopwatch), Defender at min(8, remaining).~~ M2: 10 s per CIM query cut to what is left of a 40 s budget, sections skipped when it is used up ("skipped: time budget"), Defender at min(8, remaining). Still open: invariant LCID gives "" not null.
- Audio endpoints come from `Win32_PnPEntity` (connected only), so disconnected endpoints are not listed; the agent can run `Get-PnpDevice` itself.
- ~~An M1 helper answers a cancel with "unknown message type" under the running ID; versions ship together, but gate on a capability if they stop doing so.~~ M3b: hello carries a version and capabilities, and the supporter sends a cancel (and uses every newer feature) only to a helper that lists it. Closed for helpers from 1.0 on only: a hello without `caps` is taken as the M2 set (cancel included), and an M1 helper also sends no `caps`, so it can't be told apart from an M2 one.
- ~~An abandoned `request_screen_view` (Esc in Claude Code) left the helpee's question open for hours and blocked every later tool call.~~ M2: the supporter cancels a call given up on, and an unanswered screen view question closes after 2 minutes.
- ~~The screen view prompt did not show the agent's reason; a click meant for something else could hit Allow.~~ M2: the prompt shows the note; Allow is disabled for 1 s when a question opens.
- ~~A locked screen gave a black screenshot.~~ M2: an all-black frame is an error.
- ~~The elevated helper's tray icon did not come back after an Explorer restart (UIPI blocks TaskbarCreated).~~ M2: ChangeWindowMessageFilterEx lets it through.
- ~~No helpee-side activity log on disk (spec §7.2/§8).~~ M2: `%ProgramData%\RemoteHelp\activity.log`, rotated at 1 MB.
- Scripts run as administrator in the helpee's desktop session, so in Auto mode (and with approved scripts) they can capture the screen or tick the screen view checkbox: screen view only governs the screenshot tool. The README says so. M3 ruling (design §5.9): this stays; see "M3 (install + permanent access)".
- Approval proof the agent cannot drive (Decision 11), launching programs that outlive a script, and an app icon resource are not built.
- activity.log: a standard user can silently turn the log off for a run (pre-create `RemoteHelp` in ProgramData, hold the file open, or fill the queue); dropped lines are noted in the file, but the helpee isn't told the log stopped. Not a privilege gain (folder is admin-owned with a protected DACL, opened without following links).
- activity.log: if the writer is stuck when the helper exits, the last lines can be lost (Close waits at most 2 s), and the "session ended" line is lost if the session doesn't finish within the window's 5 s close wait.

### Supporter
- `end_session` on an already ended session returns a tool error (brief-mandated); a success text would be friendlier.
- An approval dialog closed because the agent gave up (Esc in Claude Code) is audited as "declined", not as cancelled.
- The "first 1500 of N chars" truncation note counts the header, so the numbers are slightly off.
- A same-integrity process on the supporter PC can click Approve after the delay (as with MessageBox): the README trust boundary covers it.
- The rename-based `write_file` drops ACLs and attributes and fails on a read-only target (documented in the README): the agent clears read-only through `run_powershell`.
- `collapseBlanks` in the approval dialog ignores Unicode blanks (U+2003, U+3000, NBSP, U+3164, U+2800): they push content down through wrapping, not sideways.
- ~~T5→T7: a wrapped header line of a long write path could read like a Destination line.~~ Resolved in M2: every further line of a wrapped field starts with "↳" (`headerMore`), in the terminal and the dialog.
- ~~Closing the feed window hid it until the next connect, taking Stop / Require approval / End away from an open session.~~ M2: closing minimises it.
- ~~A selected line of an ended session made the feed buttons act on the only other open session.~~ M2: they show a notice instead.
- ~~The approval dialog stayed open after its session ended.~~ M2: it closes, declining.
- ~~A write approval showed "(binary data, not shown)" for anything not UTF-8.~~ M2: UTF-16 with a BOM is decoded; other data is shown as hex (first 256 bytes).
- ~~`read_file` returned up to 1 MiB by default.~~ M2: 64 KiB unless `max_bytes` asks for more (at most 1 MiB).
- `proto.WriteHash` is not domain-separated from `ScriptHash` (its comment said it was; fixed). Harmless because the helper checks each kind only against its own hash; a prefix for ScriptHash would break approved hashes across versions.

### winui (helper window)
- `CreateWindowExW` failure in winui `add()` is not checked: a rare GDI failure gives a blank control.
- ~~The "connected" text still says "Close this window to end the session" although an End session button exists: reword to mention it.~~ M2: it points at **End session** (the console keeps "close this window").
- A tiny work area can still push the End button below the window (`minActivity` floor).
- The `error` i18n key is console-only and needs a comment.
- Tests: `TestWindowPostRunsOnUIThread` order claim, and `TestFontsAndColors` is weak.

### Docs
- The README smoke test is untested on real hardware (UAC, German Windows, high DPI, several monitors) until the owner runs it.
- No user guide for the activity window beyond the README paragraph. Screenshots taken during the build are in `docs/superpowers/m2-screenshots/`.

## M3 (install + permanent access)
- ~~Classifier autoloads modules from user-writable PSModulePath while elevated → use a system-only PSModulePath for the classifier.~~ M3a: the classifier runs with a system-only `PSModulePath`.
- ~~M3: scripts that cannot read the desktop.~~ Dropped as a goal (design §5.9 ruling): anything with administrator rights can start a program in the user's session, so no split makes screen view a boundary against an admin script. Instead the setup dialog, the README and the agent's tool texts say plainly that screen view governs the screenshot tool only and that a supporter with administrator access is trusted with the PC; permanent-session scripts run as SYSTEM in session 0, which makes casual screen access harder, and that is enough.
- ~~Install like a normal app; permanent access with nobody at the PC, also logged out and after a restart; tray icon, banner, summary; turning off without admin rights; agent tools and supporter CLI.~~ M3a, built (owner smoke test pending, see "Before M3a counts as done").
- Automatic signed updates: M3b (version and capabilities in hello are in).

## M3a follow-ups
Built in milestone 3a (permanent access) and reviewed; each item is deliberately left open, with what it costs. Items the final review was asked to look at are tracked in the build ledger, not here.

### Final review (M3a + M3b)
The final whole-branch review's items (`.superpowers/sdd/2026-11-26-remotehelp-m3a-permanent-access/final-review.md`; fixes in `final-fix-report.md` there):
- ~~I1: a new pairing was unreachable for up to 10 minutes (the service connected before the supporter registered the device and then waited 10 minutes).~~ Fixed: "unknown device" has its own backoff from 15 s doubling to 10 minutes, back at 15 s while the pairing is under 10 minutes old, for a new identity or pairing, and once the relay knows the device.
- ~~I2: another standard user could take a session's fixed pipe name before the session existed: no tray icon, banner or turn-off in that session while the supporter could still connect.~~ Fixed both ways: per-serve random pipe names (`RemoteHelp.<session>.<32 hex>`, first instance made before the name is published, a new name if that fails, passed to the part on its command line and published for turn-off in `HKLM\SOFTWARE\RemoteHelp\Pipes`), and a fallback tray plus an honest turn-off error when the part can't reach a verified service while the service is installed. Owner wording sign-off for the new texts: `tray_service_failed`, `menu_details`, `service_failed_info`, `turn_off_unreachable`, `conn_wrong_server`, `conn_no_pipe`, `conn_failed`.
- ~~I3: any session lock error read as "busy" on the PC and to the supporter.~~ Fixed: only a taken lock is busy; any other lock error still refuses the session (fail closed) with the general error on the PC and `proto.ErrDataFolderUnsafe` or `proto.ErrSessionLock` to the supporter, with their own agent texts. README note corrected.
- ~~I4: the data folder and file SDDLs set no owner, so under "default owner = object creator" the elevated helper's folder was refused.~~ Fixed: `O:BA` on both, and a new `activity.log` is created with that owner too. A folder an older version already made with the admin user as owner is still refused (the agent is told to have it deleted).
- ~~M1: an outage ending just before the watchdog's first probe still blamed a good version.~~ Fixed: probes right after the start and every 30 s during each window; `unconfirmedGrace` is 10 minutes (worst case about 35 minutes against Check's 40-minute guard, checked by a test). Re-review N1 (a regression from this fix): a relay failing probes inside every window but answering at each window's end got a fresh window forever; fixed: a fresh window is given only before the 30-minute hard limit, which always wins (old version restored without blame).
- ~~M2: the Start menu entry had no `--relay`, so builds without a built-in relay failed from it.~~ Fixed: the relay the installing helper used goes into the entry when it isn't the built-in one.
- ~~M3: parts started after a turn-off were briefly told "Tom can connect".~~ Fixed: they are told `off`.
- ~~M6: 3 s UI and 5 s e2e test budgets could flake under load.~~ Fixed: 10 s where they wait for a result.
- M4 (open): turning off leaves `summaries.json`: summaries the client missed are never shown (they stay in `activity.log`), and they appear after a later re-pair. Cost: a confusing old summary after setting up again; nothing is hidden that the activity log doesn't keep.
- M5 (open, tie to code signing in M4): install copies `self` by path from a folder the user can write (the downloaded helper.exe), so a process running as the helpee could swap the file before the UAC prompt or Allow, and the swapped file is installed and runs as the service. While helper.exe is unsigned this is the same as swapping it before the UAC prompt; once it is code-signed it is a real gap: copy from a handle opened at process start with deny-write sharing (and check the signature on that handle).
- Deferred (reviewer's note kept): the elevated PowerShell (`install.runPowerShell`, the elevated executor) inherits the user's environment, such as `COR_PROFILER`. Only same-user elevation inherits it and Microsoft does not treat UAC as a boundary; over-the-shoulder elevation should get the admin's environment (believed, not verified). Optional hardening: drop `COR_*` and `COMPLUS_*` there.
- Residual from I2: `servePipes` decides "first instance" from its own count of instances, which a closing connection lowers a moment after its handle is closed. In that moment, with no instance left, it makes a non-first instance of the current name and could join a pipe that someone who read the published name made in between (it makes up a new name only when it knows it needs a first instance). Narrow, needs a hostile local user who wins a race; fold into the pipe rework below.

### Rulings and design changes
- R23: a one-time helper started during a permanent session shows its code and takes the session lock only when a supporter joins (so a window left open never blocks unattended reconnects); a code read out during a permanent session therefore fails once, with "Tom is connected right now. Close RemoteHelp and start it again …". This amends design §5.4 (the design text was updated at pre-flight); the e2e test `TestE2EBusy` covers it.
- The elevated uninstall copy runs from `%ProgramData%\RemoteHelp\uninstall-<random>.exe`, not `%TEMP%` (design §5.6 amended during the build): one extra file there until the next restart.

### Device state and session lock (`internal/device`)
- `FileStore.Save`'s rename has no retry: a `Load` at the same moment can make a `Save` fail (rare; the caller reports it).
- Public key lengths of stored and imported keys are not checked: a damaged `device.json`, device list or import file with a short key makes `ed25519.Verify` panic instead of failing.
- `OpenTrustedDir` maps every open failure to `ErrUnsafe` (as in M2): a transient error reads as "unsafe folder".
- `UserDPAPI` lives in `internal/device` though only the supporter uses it.

### Relay
- Device auth reads the record before registering the socket: a removal in that window leaves the socket connected until it reconnects.
- A device's forget request can be replayed within 5 minutes (it only forgets again).
- REST calls share the 20/min supporter limit; `/v1/device/session` has no per-IP limit.
- On device replacement a session token may go to the dying socket (the supporter's connect then times out once).
- The challenge and ready writes have no deadline; `devices.json` is committed without fsync and not validated on load.
- Tests: `TestLastSeenPersisted` doesn't reload; `TestSessionTokenExpires` discards the dial result; no REST 429 test; `TestSeenFailureIsLoggedNotFatal` may race the first `seen()` call (flake risk).

### Helper session (`internal/helper`)
- `Deps.Presence`'s doc doesn't say it must be goroutine-safe and is called twice per screenshot.
- Tests: `TestClassifierModulePathReal` can't isolate `withModulePath`; `TestSessionLockRefusesBusy` doesn't check the echoed start ID; `TestPairRequestAllowed` holds a mutex across `Fatalf`.

### Supporter, CLI and MCP
- A late Allowed after the agent cancelled `request_permanent_access` is dropped: the PC is paired but the supporter did not store it (set it up again).
- The "name taken" check can go stale while the human confirms; the Windows confirmation box doesn't close when the call is cancelled (ended/ctx checks keep it safe).
- `startEndedErr` maps any drop before hello to `ErrPCRefused` (the text says "or the connection dropped").
- The relay-error prefix wrapping is duplicated (`permanent.go`, `client.go`); `msgUnknownType` should be a proto constant.
- The pair audit line records an error for a pairing that stands with a stale-registration note; a joined stale failure repeats the note; `permanentErr` leaves `ErrBadToken`/`ErrRateLimited` unmapped and passes the helper's "cannot be set up from this helper" text instead of "too old".
- The offline text names the target as typed (an ID) instead of the PC's name; `devices remove` with the relay down prompts with the typed target.
- Cross-process `DeviceList` read-modify-write can lose an update (two supporter processes changing the list at once), and the `devices_test.go` comment claims more than the test shows; `LoadOrCreateKey` needs hard links, so it fails on a FAT/exFAT `%APPDATA%`.
- Key export passphrase buffers are not zeroed; Ctrl-C during the prompt may leave echo off.
- Tests: no tests for the session ending during the confirmation or Yes after cancel (`waitApprover.ConfirmPermanent` unused); ignored `Put`/`LoadDevices` errors in several tests; audit `pc_name` not checked; `TestFingerprint` checks shape only (add a known vector); literal U+202E in `keys_test.go` (use the escape); `ErrNotSupported` not tested through the MCP tool.

### Install and uninstall (`internal/install`)
- Uninstall removes the Apps & features and Start menu entries even when an earlier step failed, so there is no visible way to retry.
- Install copies itself by path at copy time: see final review M5 above (open, tied to code signing in M4).
- `Forget` errors are discarded without trace; a supporter cancel after Allow still completes setup and the result is lost.
- `RemoveUninstallEntry` doesn't pass `WOW64_64KEY` while `SetUninstallEntry` writes the 64-bit view (matters only for a 32-bit build).
- The PID wait can hit a reused process (bounded to 30 s); the 32-bit random uninstall name can clash with a copy pending reboot (fails closed); uninstall recreates an empty `ProgramData\RemoteHelp` on never-paired PCs.
- `undoEnable` restarts the service even when `Save(old)` failed and doesn't know the service state before `Pair`.
- Tests: `afterWrite` hook is mutable package state; `TestHoldSameRefusesLink` skips without the symlink privilege; `textsafe_test.go` has raw bidi/zero-width characters (restore `\u` escapes).

### Service (`internal/service`)
- `consolePart` picks any part when a session has several (prefer the newest); there is no guard against a second part (second tray icon) per session.
- One global "summary showing" flag with no timeout: a summary can be delayed after a user switch.
- The hello snapshot is taken before Lock/AskAllow, up to 2 minutes stale.
- `TurnOff` ignores ctx; `Run` may return mid turn-off (heals via `ErrNotPaired` at the next start).
- A malformed link error reply becomes an empty `RemoteError`.
- An unreadable or newer `summaries.json` keeps pending summaries only in memory; they are lost on restart.
- Tests: `TestTurnOffFromPart` doesn't check off-before-Remove (its fakes comment claims it).

### Service shell, WTS and pipes (Windows)
- Pipe names are now random per serve (final review I2), so squatting a name before a session exists no longer works; what is left: the owned-instance count race (see "Residual from I2" above); a failed connect drops the only listening instance for a moment; `checkClient` does two PID lookups (use `GetNamedPipeClientSessionId`); no test dials a pipe with the production `PipeSDDL`.
- Session event data is read after the handler returns (stale session ID for Lock/Unlock).
- After a service crash, published names stay in `HKLM\SOFTWARE\RemoteHelp\Pipes` until the next start clears them, and uninstall leaves that key behind (harmless leftovers); `RegistryPipes.Clear` deletes without the WOW64 flag the other calls pass (matters only for a 32-bit build).
- A session part started by hand without `--pipe` shows the fallback tray at once instead of waiting (cosmetic: the service always passes `--pipe`).
- The Application event log (diagnostics) is readable and writable by interactive users, the source is unregistered, and refused-client lines can flood it; the profile lookup error and launcher errors are not logged.
- Slow reconcile during StartPending with WaitHint 0; a single 20 s StopPending hint.
- Session parts are not in a kill-on-close job, so they survive a service crash.

### Session part and one-time helper window
- A summary is acknowledged without OK when Off destroys its window.
- An open `end_failed` box keeps `runPart` waiting after the link closes: possibly a second tray icon for a moment.
- The session part's UI imports `internal/helper` (for `ModeText`/`BannerMode`): a heavy dependency for two functions.
- Long supporter names are clipped in the 900-DIP banner.
- The busy text always names the paired supporter, even when another one-time session holds the lock; `pairer` waits on the install mutex without ctx; the `installed` message overwrites the Connected status line.
- Tests: the tray menu click path isn't tested on the UI thread; `TestTurnOffQuestionFlags` is weak; loose timing bound in `TestWindowUIAskPermanent`.
- Screenshots: no German install-link or busy-status screenshots, no tray-menu screenshot, and the German activity screenshot shows English fixture lines.
- Owner wording sign-off for new texts: `perm_note`, `your_supporter`, `turn_off_error`, `end_failed`, `screen_failed`; from the final review: the I2 fallback texts listed above.

### End-to-end tests and docs (Task 12)
- `internal/e2e/permanent_test.go` is Windows-only (the session lock is); it drives the portable service core with fakes, so the README smoke test is the only check of the service shell, WTS, the session part, the pipes and the real install.
- ~~The new e2e tests use 5 s budgets per step, like the M1/M2 ones: on a heavily loaded PC they could time out (flake risk, as `TestE2ELargeEscapedOutput` once did under the full suite).~~ Final review M6: 10 s (`waitCtx`).
- The README smoke test for M3a is untested on real hardware until the owner runs it.

## M3b follow-ups
Built in milestone 3b (signed automatic updates) and reviewed; each item is deliberately left open, with what it costs.

### Rulings (spec deviations for the owner)
- M3b plan Decision 6 kept: the new version confirms when the relay answers its device connection (ready, unknown device or bad key) or it finds itself not paired; while the relay doesn't answer the watchdog either, the watchdog waits up to 30 minutes (the spec says 2 minutes), then restores the old version without skipping the new one. Cost if wrong: a broken version can run for up to 30 minutes during an outage.
- M3b plan Decision 10 kept: a `hello` without `caps` means the M2 set, cancel included (the spec says "only features the helper lists"); the M2 cancel follow-up is closed for helpers from 1.0 on only.
- Install and permanent setup keep a newer installed program (by the Apps & features version) instead of replacing it with an older one-time helper, and keep that version in the entry; the helpee is not told. The new version's confirmation writes its version to Apps & features.

### Updater, watchdog and install (Task 4)
- ~~An outage that ends before the watchdog's first probe blames a good version (Task 4 FINAL REVIEW ATTENTION).~~ Final review M1: the watchdog probes right after the start and every 30 s during each window, so any outage it saw gives the new version a fresh window.
- M3b plan Decision 5's power-loss gap: a power loss after the replace leaves no watchdog. A broken new version is then not rolled back (manual reinstall); a working one confirms when it reaches the relay.
- A version that confirms and only fails later (crashes after reaching the relay) is never rolled back: the SCM recovery actions restart it.
- If restoring the old file fails (the new version can't be stopped or its file stays busy for 3 tries), the new version is left running and `update.json` unchanged, so it can still confirm; the event log says so.
- `update.json` that can't be read or parsed stops update checks until it is fixed or deleted (fails closed; reported in the event log every 6 hours).
- The updater takes the relay address from `device.json` when the service starts; a pairing with another relay restarts the service, so this only matters if `device.json` is changed by hand.
- `update-watch` is not single-instance (only SYSTEM from the program folder can start it); its start falls back to no `CREATE_BREAKAWAY_FROM_JOB` if a job refuses breakaway.
- A verified `helper.new.exe` kept after a busy check (up to 32 MiB) stays in Program Files until the next check uses or replaces it.
- No manifest expiry: a relay can keep serving an older signed version that is still newer than a PC's (it can't downgrade, but can hold PCs back). Accepted in the pre-flight trust review.
- The watchdog's success and failure messages all go to the event log as warnings (the service's diagnostic source has one level).

### Minor (deferred from the M3b task reviews)
- Task 1: the exchange checks `need` before `ended`, so an ended session can answer `TooOldError` (`requests.go`); a long unwrapped doc comment in `requests.go`; the capability list lives in three places (`proto.LegacyCaps`, `mcpserver.knownCaps`, the supporter's features: add `proto.AllCaps`); the agent is not told why after a fail-closed `SetSupervised` end; `"caps":[]` is untested and `TestOldHelperNoCancel` is a timing-based negative.
- Task 2: `build.ps1 -Release` checks "not 0.0.0" by string (`00.0.0` passes); a failed `-Release` leaves signed files in `bin\release`; the `ParsePrivateKey` doc says it trims nothing, but base64 decoding skips `\r\n`; `TestKeyFileDACL` doesn't check the ACE mask, some test writes ignore errors, and the `CREATE_NEW` exists path is untested; `Verify` accepts duplicate or case-variant keys in the signed payload (defence in depth only: the bytes are signed).
- Task 3: the size error always says "more than" (`client.go`); the redirect limit allows 4, not 5; the early `Content-Length` refusal is untested, `TestUpdateOtherNames404` only checks "not 200", and test writes ignore errors; no per-IP limit or `WriteTimeout` on the relay's update routes (M4 hosting); on a Windows relay, a download in progress keeps `helper.exe` from being replaced (operator docs).

## Modern UI follow-ups

The modern look (palette, owner-drawn buttons, start screen, install and
uninstall wizard, new icon, restyled windows) is finished; screenshots are in
`docs/superpowers/ui-screenshots/` (`scripts\shots.ps1` makes them again).

### New texts awaiting sign-off
Both languages are in `internal/i18n/i18n.go`. The owner should read them once.

- Dialog buttons (English / German): `ok` OK / OK, `yes` Yes / Ja, `no` No / Nein.
- Start screen: `start_sub` "What would you like to do?" / "Was möchten Sie tun?"; `start_help` "Get help now" / "Jetzt Hilfe bekommen"; `start_help_desc` "Your supporter connects to this PC once." / "Ihr Helfer verbindet sich einmalig mit diesem PC."; `start_install` "Install on this PC" / "Auf diesem PC installieren"; `start_install_desc` "For ongoing support." / "Für dauerhafte Betreuung."; `version` "Version %s".
- Shared buttons: `cancel` Cancel / Abbrechen; `close` Close / Schließen; `try_again` Try again / Erneut versuchen; `open_app` "Open RemoteHelp" / "RemoteHelp öffnen".
- Install wizard: `inst_title` "Install RemoteHelp" / "RemoteHelp installieren"; `inst_text` (what is installed, and that installing alone gives nobody access); `inst_location` "Location: %s" / "Ort: %s"; `inst_button` Install / Installieren; `inst_running` "Installing…" / "Wird installiert …"; steps `inst_step_copy`, `inst_step_shortcut`, `inst_step_entry`; `inst_done_title` "RemoteHelp is installed" / "RemoteHelp ist installiert"; `inst_failed_title` "Installation failed" / "Installation fehlgeschlagen".
- Uninstall wizard: `uninst_title` "Remove RemoteHelp" / "RemoteHelp entfernen"; `uninst_text` (permanent access is removed, the activity log stays); `uninst_button` Remove / Entfernen; `uninst_running` "Removing…" / "Wird entfernt …"; steps `uninst_step_service`, `uninst_step_access`, `uninst_step_shortcuts`, `uninst_step_entry`; `uninst_done_title` "RemoteHelp was removed" / "RemoteHelp wurde entfernt"; `uninst_failed_title` "Removal incomplete" / "Entfernen unvollständig".
- The old texts and keys are unchanged.

### Code signing (M4)
UAC and Windows show "Unknown publisher" until the code-signing certificate
of milestone 4 is in place; the program name already reads "RemoteHelp". Until
then the owner should expect the SmartScreen warning described in the helpee
instructions.

### Parked by the reviews (nothing blocks the release)
Left open on purpose; each is small.

- Screenshots: the helper captures can fail now and then with "PrintWindow gave no complete, stable picture" when the PC is busy; run `scripts\shots.ps1` again. High-contrast edit boxes keep light scroll bars.
- Buttons and controls (`internal/winui`): no pixel-level paint tests and no handle-leak test; the check box does not repaint when the keyboard-focus state changes; a hover can stick when a button is disabled or hidden; a few stale comments and an unused ellipse helper; shield and description setters do not check that the control is a button; some tests called `t.Fatal` on the UI goroutine, which turns a failure into a 5 s stall (fixed: the callbacks record and the test goroutine asserts); the Enter-key tests use sleeps.
- Surfaces and lists: a spinner in a step list can stop a screenshot from settling; step lists keep their timer running when hidden; a window region leaks if setting it fails; edit boxes have no disabled-text colour; the list measures rows again only when the width changes, not for a font change at the same width.
- Dialogs: the icon bar colour is fixed when a dialog opens (no repaint if the theme changes while it is open); the foreground flag of the native message box is not mapped; very long texts or three or more buttons are not checked against the 400 DIP width; the dialog test does not reset DPI with `defer`; a second End request shows nothing (no flash).
- Icons: the window's small icon stays at the 96 DPI size when the DPI changes, and the tray icon is not refreshed on a DPI change.
- Install and uninstall wizards: shipped code contains test drivers (`PressChoice`, `PressButton`, `Notice`, `Choices`) that could sit behind a build tag; "Open RemoteHelp" double-clicked can start two copies; a start position of (0,0) means "centre"; a retried progress page leaves hidden step controls behind; the shell-user launch has no desktop set; `TestStartElevationCancelled` has a small race on its second round. Version parts above 65535 pass `build.ps1` but fail in `mkwinres` (loudly).
- Install and uninstall code: a duplicated report closure and the doc comment order of `Uninstall`.
- Code window and banner: the `banner_idle` text is not used; the status line repeats the first activity line (older behaviour); in the narrow layout the End button sits on the Allow/Deny row, which could be mis-clicked; the narrow layout is only tested by forcing it; the summary heading is 16 DIP, not the 18 in the spec (there is no 18 style); the banner has a full border, not only a bottom one.
- Supporter windows: the agent's note is inside the header box, not muted below it; there is no test that Esc declines; the header box shows a disabled scroll bar when the text fits.
- Tests: the row-width test is weak (it would also pass on the old code); the fix for the install caption was checked at package level only.
- Known load flakes (they pass when run alone): `TestExecutorCancelKillsTree`, `TestFocusRingFromKeyboard`, `TestTabShowsFocusRing`, supporter `TestFeedWindowLines`.

## M4 (hosting & release)
- Relay: per-IP cap on unauthenticated `/v1/helper` + bounded channel allocation; small read limit before pairing; `accounts.json` unique temp + fsync + lock; HTTP IdleTimeout, graceful shutdown, warn on zero accounts; reload accounts without restart; tests for 1008/1003/1013 close paths; X-Forwarded-For behind a proxy; TLS/autocert.
- Crypto polish: bind PAKE to the channel number (`InitCurveWithIdentities`); derive the confirmation key via HKDF; `fail()` returns raw transport error on local Close; Recv doc; reflection test; stricter ParseCode.
- Transport: WebSocket adapter accepts text frames; adapter tests; Pipe concurrency tests.
- build.ps1: `/p ""` dropped by PS 5.1, password on the command line, no signtool check, 12 MB helper size not enforced. Real code-signing certificate; with it, install must copy helper.exe from a handle opened at process start with deny-write sharing and check the signature there (final review M5, M3a follow-ups).
- `--token` on argv → env var or prompt.

## Classifier (fail-safe leftovers, any milestone)
- `Get-Help -S` prefix heuristics; `$t::Delete` crashes the classifier (fails safe, no reason); computed `-OutVariable` names; computed WSMan paths (not exploitable without -Force); `-Online` denied globally; `nslookup ''`; normal `-KeyOnly` / `-OperationTimeoutSec` forms blocked; `-Filter` word check blocks values like 'From' and misses digit/_/fullwidth keyword forms (moot: class is fixed).

## Decisions made during the build (for the owner to check)
Each with what it costs if wrong.
1. Module path `github.com/tomtomat0/newhelp` — one rename.
2. Go install / git init done before Task 1; added `.gitattributes` (`* text=auto eol=lf`) — trivial.
3. Product name stays "RemoteHelp" in user-facing text; repo name isn't a product decision — rename later.
4. Built directly on `main` (owner's choice); pushed once after the final review.
5. Relay hardening (helper rate limit) deferred to M4 — DoS on a hosted relay before M4. (Keepalive pings were later pulled into M1.)
6. Malformed run body → `error{"invalid run"}` — one string.
7. Executor uses `-Command` + base64 instead of `-EncodedCommand` (PS 5.1 forces CLIXML stderr) — none.
8. Job kill-on-close kills processes a script starts — agent can't leave windows open in M1.
9. Classifier: explicit named-cmdlet allowlist instead of "Get/Test verbs are read-only" — more approval prompts for harmless reads.
10. BOM-less UTF-8 `$OutputEncoding` — none.
11. WMI class allowlist, literal class only, no -Query, root\cimv2 only — some WMI reads need approval.
12. `-Force` not exempt; any `WSMan:` reference denied — `gci -Force` needs approval.
13. `Get-Command` removed from the allowlist — needs approval when used.
14. WMI `-Property` must be identifiers/`*`; `-Filter` rejects FROM/SELECT/ASSOCIATORS/REFERENCES/`;` — unusual filters need approval.
15. Any failed pairing burns the code; backoff; give up after 10 dial failures. Later revised: backoff resets only after a successful handshake, expiries don't count, after 5 failed handshakes the helpee must press Enter — none.
16. Truncated approval text warns "Only the first … are shown. Decline unless…" — none.
17. `list_sessions` returns `{"sessions":[...]}` (MCP structured output must be an object) — none.
18. Manual two-PC smoke test deferred to the owner — real UAC and German console untested until then.
19. `Get-BitLockerVolume` removed (recovery passwords would reach the model provider) — BitLocker status reads need approval.
20. Relay keepalive in M1 (Review Focus #3); a failed ping ends the channel only if no data moved — a vanished peer mid-transfer is detected after one more message + ping cycle.
21. Approval dialog stays MessageBox with 40-line × 100-char caps for M1 — very long scripts must be declined or reviewed elsewhere.
22. Approval proof is SHA-256 script binding, trust boundary documented — an agent with shell/desktop automation on the supporter PC can bypass approvals.
23. Code is 8 digits (4 channel + 4 secret) instead of the spec's 6, so the relay never learns the secret.
