# RemoteHelp M1 — follow-ups and decisions

Milestone 1 (core session) is complete: relay, encrypted channel, helper.exe, supporter + MCP, e2e tests, build script, README. All items below are known, reviewed, and deliberately left for later milestones. Nothing here blocks M1, except the owner's manual smoke test.

## Before M1 counts as done
- [ ] Owner runs the manual two-PC smoke test in README.md ("Manual smoke test"), including a 70-line approval, typing `ja` at the Allow prompt, a 1 MiB output, and closing the helper window mid-command. Also check Claude Code's MCP tool-call timeout against the 2-minute Allow wait and long approvals.

## M2 (helper window, screen view, file tools)
- Approval UI: replace MessageBox with a scrollable read-only dialog with delayed-enable buttons (M1 caps display at 40 lines × 100 chars). Escape remaining invisible characters (Mn variation selectors, U+2800, private use); account for display width.
- Approval proof: a separate approval channel the agent process cannot drive (M1's SHA-256 binds *which* script, not *who* approved; see README trust boundary).
- Processes started by scripts die when the script ends (job kill-on-close); agent can't leave apps/Settings open for the helpee. Needs breakaway for deliberate launches.
- Live command feed / stop control for the human in MCP mode (spec §7.5 Auto mode).
- Helper: expired code says "That code didn't work" (onCode has no reason); English error text in German UI; invalid `--lang` English-only; AskAllow not cancellable (supporter leaving during the prompt is noticed only after the helpee answers); window close during AskAllow sends no `end`.
- Supporter: audit write errors ignored, no pre-send audit line, cancelled runs logged without outcome; `Manager.Get` forgets ended sessions inconsistently; `ConfigPath` can be relative; `End` with cancelled ctx drops the end frame.
- MCP: `isUnknown` string-prefix contract → sentinel error; `end_session` should map ErrSessionEnded; output duplicated in text + structured content; test gaps (approve=true, helper drop, denied, wrong code, timeout forwarding).
- Helper session: nil Exec/Classify/UI panics (guard or doc); busy/invalid runs reset the idle timer; helper never pings (only the relay does).
- Supervised-mode product decisions: read-only commands can reach UNC paths with the helpee's credentials; `Test-Connection -Source/-Credential` authenticates to another host (deny `^Source$`); sensitive read-only data reaches the agent's model provider.

## M3 (install + permanent access)
- Classifier autoloads modules from user-writable PSModulePath while elevated → use a system-only PSModulePath for the classifier.

## M4 (hosting & release)
- Relay: per-IP cap on unauthenticated `/v1/helper` + bounded channel allocation; small read limit before pairing; `accounts.json` unique temp + fsync + lock; HTTP IdleTimeout, graceful shutdown, warn on zero accounts; reload accounts without restart; tests for 1008/1003/1013 close paths; X-Forwarded-For behind a proxy; TLS/autocert.
- Crypto polish: bind PAKE to the channel number (`InitCurveWithIdentities`); derive the confirmation key via HKDF; `fail()` returns raw transport error on local Close; Recv doc; reflection test; stricter ParseCode.
- Transport: WebSocket adapter accepts text frames; adapter tests; Pipe concurrency tests.
- build.ps1: `/p ""` dropped by PS 5.1, password on the command line, no signtool check, 12 MB helper size not enforced. Real code-signing certificate.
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
