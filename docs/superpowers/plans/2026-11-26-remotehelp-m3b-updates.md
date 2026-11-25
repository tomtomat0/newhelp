# RemoteHelp M3b (signed automatic updates) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Installed helpers update themselves from the relay with nobody at the PC, only to versions signed with the owner's release key, never during a session and never backwards, and go back to the previous version if the new one doesn't reach the relay; helpers and supporters tell each other their version and capabilities.

**Architecture:** A version package set by the build; `hello` carries version and capabilities and the supporter gates features on them. A Go signing tool (`cmd/rhsign`) signs a small manifest; the relay serves a folder with `manifest.json` and `helper.exe`; the service's updater (portable core in `internal/update`, fakes for files and SCM) checks every 6 hours, downloads and verifies, and hands the swap to a watchdog running from the previous exe, which replaces the file atomically, starts the new service and rolls back if it doesn't confirm within 2 minutes.

**Tech Stack:** Go 1.27.4, `crypto/ed25519`, `crypto/sha256`, `net/http`, `golang.org/x/sys/windows` (+ `svc/mgr`), existing M3a packages (`device`, `service`, `relay`). No new modules.

**Spec:** `docs/superpowers/specs/2026-11-25-remotehelp-m3-permanent-access-design.md` §5.7 and §6 (update key), on top of `docs/superpowers/plans/2026-11-26-remotehelp-m3a-permanent-access.md` (must be done first).

## Global Constraints

- Everything from M3a's Global Constraints holds (no new modules, no cgo, `helper.exe` ≤ 12 MB, German and English for the client, English for agent and CLI, tests without admin rights including the linux vet list plus `./internal/update ./internal/version ./cmd/rhsign`, commits on `main` ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`, no push).
- The release private key never enters the repo or the relay: `.gitignore` gets `release.key`; only the public key is built in (`-ldflags -X main.releaseKey=<base64>`).
- The helper verifies the signature before it parses or acts on anything in the manifest, and checks size and SHA-256 before the new file can replace the old one.
- No update while a session runs: the updater holds the M3a session lock from download until the service exits.
- No downgrade: only a strictly newer `major.minor.patch` is installed.
- The one-time `helper.exe` never updates itself (non-goal).

## Decisions made for M3b (owner unattended; recorded for review)

1. **Signing tool in Go** (`cmd/rhsign keygen|sign|verify`), because Windows PowerShell 5.1 has no Ed25519; `scripts/release-key.ps1` and `build.ps1 -Release` call it. The key file is the base64 seed, restricted to the current user (DACL), no passphrase. Cost if wrong: a copied file is the key; adding a passphrase later touches only `rhsign`.
2. **Manifest format** (pinned in Task 2): the exact payload bytes are signed with a context prefix and verified before parsing; unknown payload fields are ignored (forward compatible); `product` must be `helper-windows-amd64`. Cost: a format bump (`rh-update-v2`).
3. **Update files are public** (no token): they are signed and contain nothing secret.
4. **URL** in the manifest is the relay-relative path `/v1/update/helper.exe`; an absolute URL must be `https://`.
5. **Swap by a watchdog running the previous exe:** the service copies `helper.exe` to `helper.old.exe`, starts `helper.old.exe update-watch` detached and exits; the watchdog waits for the service to stop, replaces `helper.exe` with `helper.new.exe` in one `MoveFileEx(REPLACE_EXISTING|WRITE_THROUGH)`, starts the service and waits for confirmation. Power loss leaves a whole old or a whole new `helper.exe`. Cost if wrong: power loss *after* the replace with a broken new version has no watchdog left: manual reinstall.
6. **Rollback criterion:** the new service confirms when the relay accepts its device connection (`ready`), within 2 minutes of start. If the watchdog's own probe of `GET /v1/update/manifest` fails too, the new version is not blamed: the wait is extended in 2-minute steps up to 30 minutes, then the old version is restored *without* marking the new one failed.
7. **A version that failed is skipped** until a newer one is published (`update.json` `skip`).
8. **Schedule:** first check 2 minutes after the service starts, then every 6 hours; session lock busy → retry in 10 minutes.
9. **No release key built in → no update checks** (developer builds). Version default `0.0.0`; the build sets it (`-Version` / `REMOTEHELP_VERSION`, `^\d+\.\d+\.\d+$`).
10. **Capabilities:** a `hello` without `caps` means the M2 set (`cancel`, `set_mode`, `files`, `screenshot`, `system_info`); from now on helpers always send their full list. M3a-installed PCs (no updater, no caps) are reinstalled by hand once.
11. **Limits:** manifest ≤ 64 KiB, update ≤ 32 MiB.
12. **Files:** `helper.new.exe`, `helper.old.exe`, `helper.bad.exe` in the program folder (Program Files ACL); `update.json` in `device.DataDir()` with M3a's `FileSDDL`.

## Review Focus

1. A download cut off, a relay serving a different or bigger file than the manifest says → file removed, nothing replaced, retried at the next check. (Task 3 `TestDownloadShort`, `TestDownloadTooLarge`, `TestDownloadChecksHash`; Task 4 `TestCheckBadHash`.)
2. A new version that crashes at start or can't reach the relay → the old one is back within about 2.5 minutes and the new one is not tried again. (Task 4 `TestWatchdogRollback`, `TestFailedVersionSkipped`.)
3. The internet or relay is down while the new version starts → the update is not blamed or blocked forever. (Task 4 `TestWatchdogRelayDownNotBlamed`.)
4. A hostile relay serves an old but validly signed manifest, a manifest for another product, or a manifest signed by another key → refused before anything is downloaded. (Task 2 `TestVerifyRules`, `TestVerifyBadSig`; Task 4 `TestCheckNoDowngrade`; Task 4 `TestE2EUpdateBadSignature`.)
5. Mixed versions: a supporter talking to an M2 helper (no `caps`) or to a helper lacking a capability → a clear "too old" error, and no `cancel` sent to a helper that doesn't list it. (Task 1 `TestOldHelperNoCancel`, `TestFeaturesGated`.)

---

### Task 1: Version and capabilities in `hello`

**Files:**
- Create: `internal/version/version.go`, `version_test.go`
- Modify: `internal/proto/proto.go` (+ test), `internal/helper/session.go` (+ test), `internal/supporter/client.go`, `requests.go`, `permanent.go` (+ tests), `internal/supporter/mcpserver/server.go` (+ test), `scripts/build.ps1`, `cmd/helper/main.go` (passes `version.Version` to `install.Install`/`PairDeps.Version` instead of `"0.0.0"`)

**Interfaces — Produces:**
```go
package version
var Version = "0.0.0" // -X github.com/tomtomat0/newhelp/internal/version.Version=1.4.0
type V struct{ Major, Minor, Patch int }
func Parse(s string) (V, error) // exactly three dot-separated decimal numbers, each 0–99999
func (a V) Less(b V) bool; func (a V) String() string
func Current() V                // Parse(Version); 0.0.0 if invalid
package proto
const ( CapCancel = "cancel"; CapSetMode = "set_mode"; CapFiles = "files"; CapScreenshot = "screenshot"
        CapSystemInfo = "system_info"; CapPermanentSetup = "permanent_setup"; CapPermanent = "permanent" )
var LegacyCaps = []string{CapCancel, CapSetMode, CapFiles, CapScreenshot, CapSystemInfo}
// Hello gains: Version string `json:"version,omitempty"`; Caps []string `json:"caps,omitempty"`
func (h Hello) Has(c string) bool // nil Caps → LegacyCaps
```
`helper.Serve` sets `Version = version.Version` and `Caps` = the five legacy caps, plus `permanent_setup` when `Deps.Pair != nil`, plus `permanent` when `Info.Permanent`. Supporter: the cancel sent when the agent gives up a call goes out only if `Has(CapCancel)`; `StopCurrent` → `ErrNotSupported` without it; `SetSupervised` needs `set_mode`; `ReadFile`/`ListDir`/`WriteFile` need `files`; `Screenshot`/`AskScreenView` need `screenshot`; `SystemInfo` needs `system_info`; `RequestPermanent` needs `permanent_setup` — all checked before sending. MCP: `connectOut` adds `version`, `caps`; connect text adds "Helper version <v>." (or "Helper version unknown (older than 1.0)."); `mcp.Implementation.Version = version.Version`. `build.ps1`: `param([string]$Version = $env:REMOTEHELP_VERSION)` (Task 2 adds `-Release`), default `0.0.0`, validated, passed as `-X …/version.Version=$Version` to all three binaries.

- [ ] **Step 1: Tests:** `TestParse` (`1.4.0` ok; `1.4`, `v1.4.0`, `1.4.0-rc1`, `-1.0.0`, `100000.0.0` errors), `TestLess` (1.4.0 < 1.10.0; equal not less); proto `TestHelloHas` (nil → legacy, explicit list respected, round-trip); helper `TestHelloVersionAndCaps` (with Pair → `permanent_setup`; permanent Info → `permanent`; version string); supporter `TestOldHelperNoCancel` (helper hello with caps lacking `cancel`: agent gives up a call → no `cancel` on the wire, the busy token is freed when the reply comes; `StopCurrent` → `ErrNotSupported`), `TestFeaturesGated` (each gated call with the cap missing → `ErrNotSupported`, nothing sent), `TestLegacyHelloAllowsM2Features`; MCP `TestConnectShowsVersion`.
- [ ] **Step 2–4:** run → FAIL; implement; run `go test ./... && go vet ./...` → PASS; `.\scripts\build.ps1 -Version 1.0.0` builds.
- [ ] **Step 5: Commit** `feat: version and capabilities in hello; supporter gates features`

### Task 2: Release key, signed manifest, `rhsign`

**Files:**
- Create: `internal/update/manifest.go`, `manifest_test.go`; `cmd/rhsign/main.go`, `main_test.go`, `keyfile_windows.go`, `keyfile_other.go`; `scripts/release-key.ps1`
- Modify: `scripts/build.ps1` (`-Release`), `.gitignore` (`release.key`)

**Interfaces — Produces:**
```go
package update
const Product = "helper-windows-amd64"; SigContext = "rh-update-v1\n"; MaxSize = 32 << 20; MaxManifest = 64 << 10
type Manifest struct { Product string `json:"product"`; Version string `json:"version"`; SHA256 string `json:"sha256"`; Size int64 `json:"size"`; URL string `json:"url"` }
var ErrBadSignature = errors.New("update: manifest signature is not valid")
func Sign(m Manifest, key ed25519.PrivateKey) ([]byte, error)
func Verify(b []byte, pub ed25519.PublicKey) (Manifest, error)
func ParsePublicKey(s string) (ed25519.PublicKey, error) // base64 std, 32 bytes
func ParsePrivateKey(s string) (ed25519.PrivateKey, error) // base64 std seed, 32 bytes
```
Format (document in `manifest.go`):
```
manifest.json = {"payload":"<base64 std of P>","sig":"<base64 std of Ed25519(releaseKey, "rh-update-v1\n" || P)>"}
P (UTF-8 JSON, the exact signed bytes) = {"product":"helper-windows-amd64","version":"1.4.0","sha256":"<64 lowercase hex>","size":<bytes>,"url":"/v1/update/helper.exe"}
Verify: len(b) ≤ MaxManifest → decode → check sig over SigContext||P (else ErrBadSignature) → parse P →
        product == Product, version.Parse ok, sha256 = 64 lowercase hex, 0 < size ≤ MaxSize,
        url = "/v1/update/" + [A-Za-z0-9._-]+ (no "..") or "https://…"
```
`rhsign keygen --out DIR` (refuses if `DIR\release.key` exists; writes `release.key` = base64 seed + "\n" with a DACL for the current user only on Windows / 0600 elsewhere, and `release.pub`; prints the public key); `rhsign sign --key FILE --exe FILE --version V [--url /v1/update/helper.exe] --out FILE`; `rhsign verify --pub B64 --manifest FILE [--exe FILE]` (also checks size and hash). Commands are `run(args []string, stdout, stderr io.Writer) int` for tests. `scripts/release-key.ps1 [-OutDir $HOME\RemoteHelp-release-key]` runs `go run ./cmd/rhsign keygen` and prints what to do: copy the folder to two offline USB sticks, delete it from the PC, set `REMOTEHELP_RELEASE_PUB` for every build and `REMOTEHELP_RELEASE_KEY` (path) only for release builds. `build.ps1`: if `REMOTEHELP_RELEASE_PUB` is set, the helper gets `-X main.releaseKey=…`; `-Release` requires `-Version`, both env variables and a non-0.0.0 version, signs with signtool first (if configured), then `rhsign sign` → `bin\release\manifest.json`, copies `bin\helper.exe` to `bin\release\helper.exe`, runs `rhsign verify` on the result.

- [ ] **Step 1: Tests:** `TestSignVerify`; `TestVerifyBadSig` (one payload byte flipped; other key; signature over P without the context prefix; truncated sig → `ErrBadSignature`); `TestVerifyRules` (table: other product, `1.4`, uppercase hex, size 0 and 32 MiB+1, `http://` URL, `/v1/update/../x`, `/other/helper.exe`, manifest > 64 KiB → errors; unknown extra field → ok); `TestParseKeys`; rhsign `TestKeygenRefusesOverwrite`, `TestSignAndVerifyCommands` (temp exe; verify detects a changed exe), `TestKeyFileDACL` (Windows: only the current user's ACE).
- [ ] **Step 2–4:** run `go test ./internal/update ./cmd/rhsign` → FAIL; implement; run → PASS; `.\scripts\build.ps1 -Release -Version 1.0.1` with a throwaway key from `release-key.ps1 -OutDir $env:TEMP\rk` produces a manifest that `rhsign verify` accepts (delete the throwaway key afterwards).
- [ ] **Step 5: Commit** `feat(update): signed update manifest, rhsign, release key script`

### Task 3: Relay update folder and the download client

**Files:**
- Modify: `internal/relay/server.go` (+ `update_test.go`), `cmd/relay/main.go` (`--updates DIR`), `internal/relay/device_client.go` (export `HTTPURL`)
- Create: `internal/update/client.go`, `client_test.go`

**Interfaces — Consumes:** Task 2. **Produces:**
```go
// relay
// Options gains UpdatesDir string ("" = the two routes answer 404)
func HTTPURL(base string) string // ws:// → http://, wss:// → https://, http(s) unchanged
// update
type Client struct { BaseURL string; HTTP *http.Client }
func (c Client) Manifest(ctx context.Context) ([]byte, error)                 // GET /v1/update/manifest, ≤ MaxManifest
func (c Client) Download(ctx context.Context, m Manifest, dst string) error // GET url; at most Size+1 bytes read; size or SHA-256 mismatch → dst removed, error
func Decide(m Manifest, current version.V, skip string) (newer bool)        // strictly newer and != skip
```
Relay routes: `GET /v1/update/manifest` → `<dir>\manifest.json` (`application/json`, `Cache-Control: no-cache`); `GET /v1/update/helper.exe` → `<dir>\helper.exe` (`application/octet-stream`, `http.ServeContent`). Nothing else under `/v1/update/` (404), no listings, files opened per request (the owner can replace them without a restart). `--updates` must name an existing folder at start.

- [ ] **Step 1: Tests:** relay `TestUpdateFilesServed`, `TestUpdateMissing404`, `TestUpdateOtherNames404` (`/v1/update/accounts.json`, `/v1/update/..%2fdevices.json`), `TestUpdatesDirUnset404`; client `TestManifestTooLarge`, `TestDownloadChecksHash` (wrong content → error, dst gone), `TestDownloadTooLarge` (server sends more than Size), `TestDownloadShort` (connection closed early), `TestDownloadAbsoluteHTTPRefused`, `TestDecide` (older, equal, newer, skipped, newer than skipped).
- [ ] **Step 2–4:** run → FAIL; implement; run `go test ./... && go vet ./...` → PASS. **Step 5: Commit** `feat(relay,update): update folder and verified download`

### Task 4: Service updater, watchdog and rollback; end-to-end tests and docs

**Files:**
- Create: `internal/update/updater.go`, `watchdog.go`, `files_windows.go`, `scm_windows.go`, `fakes_test.go`, `updater_test.go`, `watchdog_test.go`
- Modify: `internal/service/service.go`, `device_loop.go` (+ test: `OnRelayReady` hook), `cmd/helper/main.go` (`releaseKey` ldflag; role `update-watch`), `internal/i18n/i18n.go`
- Create: `internal/e2e/update_test.go`; Modify: `README.md`, `docs/superpowers/2026-11-20-m1-followups.md`

**Interfaces — Consumes:** Tasks 1–3, M3a `device.Lock`, `device.JSONStore`, `service.Deps`. **Produces:**
```go
const FirstCheck = 2 * time.Minute; CheckInterval = 6 * time.Hour; BusyRetry = 10 * time.Minute
const ConfirmWindow = 2 * time.Minute; MaxBlameWait = 30 * time.Minute
type Files interface { Copy(from, to string) error; Replace(from, to string) error /* MoveFileEx REPLACE_EXISTING|WRITE_THROUGH */; Remove(p string) error; Exists(p string) bool }
type SCM interface { Stop(timeout time.Duration) error; Start() error; WaitStopped(timeout time.Duration) error }
type Pending struct { From string `json:"from"`; To string `json:"to"`; Started time.Time `json:"started"`; Confirmed bool `json:"confirmed,omitempty"`; Skip string `json:"skip,omitempty"` } // update.json
type Outcome int; const ( NoUpdate Outcome = iota; Busy; Applied )
type Updater struct {
    Client Client; Pub ed25519.PublicKey; Current version.V; ProgramDir string
    Files Files; State device.JSONStore; Lock device.Lock
    StartWatchdog func(oldExe string) error  // "<oldExe> update-watch", DETACHED_PROCESS|CREATE_NEW_PROCESS_GROUP|CREATE_BREAKAWAY_FROM_JOB
    Exit func()                              // stops the service (Execute returns, exit code 0)
    Log func(line string); Lang string; Now func() time.Time; After func(time.Duration) <-chan time.Time
}
func (u *Updater) Loop(ctx context.Context)            // returns at once if Pub == nil
func (u *Updater) Check(ctx context.Context) (Outcome, error)
func (u *Updater) Confirm()                            // service's OnRelayReady: Pending.To == Current && !Confirmed → Confirmed, log act_updated once
type Watchdog struct { Client Client; Files Files; SCM SCM; State device.JSONStore; ProgramDir string; Log func(string); Lang string; Now func() time.Time; After func(time.Duration) <-chan time.Time }
func (w *Watchdog) Run(ctx context.Context) error
// service.Deps gains OnRelayReady func() (called each time the relay answers ready) and Updater interface{ Loop(context.Context) } (nil = none)
```
`Check` order: `Manifest` → `Verify` (fail → error, nothing else) → `Decide` with `Pending.Skip` → `Lock.TryLock` (busy → `Busy`) → `Download` to `helper.new.exe` → `Copy(helper.exe, helper.old.exe)` → save `Pending{From, To, Started}` → `StartWatchdog(helper.old.exe)` → `Exit()` → `Applied` (the lock stays held until the process ends; on any error before `StartWatchdog` the new file is removed and the lock released). `Watchdog.Run`: `WaitStopped(60 s)` → `Replace(helper.new.exe, helper.exe)` → `Start` → poll `Pending.Confirmed` every 5 s for `ConfirmWindow`; not confirmed and the watchdog's own `Manifest` probe fails → extend by 2 min up to `MaxBlameWait`, then restore without `Skip`; not confirmed with the relay reachable → `Stop(30 s)` → `Copy(helper.exe, helper.bad.exe)` → `Copy(helper.old.exe, helper.exe.tmp)` + `Replace(helper.exe.tmp, helper.exe)` → save `Pending{Skip: To}` → `Start` → log `act_update_failed`. Confirmed → done. `cmd/helper`: `var releaseKey string` (ldflag); the service passes an `Updater` only when it parses; role `update-watch` runs `Watchdog` with the activity log (closed before exit).

i18n (en / de): `act_updated` "Updated RemoteHelp to %s" / "RemoteHelp auf %s aktualisiert"; `act_update_failed` "Update to %s failed; RemoteHelp %s was restored" / "Update auf %s fehlgeschlagen; RemoteHelp %s wurde wiederhergestellt".

- [ ] **Step 1: Tests (fakes, fake clock):** `TestLoopNoKey` (no request ever), `TestLoopSchedule` (first check at 2 min, next at +6 h; Busy → +10 min), `TestCheckNoDowngrade` (equal and older → `NoUpdate`, no download), `TestCheckBadSignature` (no download request, no file calls), `TestCheckBadHash` (`helper.new.exe` removed, no Copy, lock released), `TestApplyOrder` (calls in the order above; Pending saved before `StartWatchdog`; `Exit` last; lock never released), `TestCheckBusy`, `TestConfirmLogsOnce`, `TestFailedVersionSkipped` (skip 1.4.0: manifest 1.4.0 → `NoUpdate`, 1.4.1 → `Applied`), `TestWatchdogConfirmed` (Replace then Start; no rollback), `TestWatchdogRollback` (2 min without confirm, relay reachable → Stop, restore, `Skip`, Start, log line in German when Lang de), `TestWatchdogRelayDownNotBlamed` (probe fails → waits up to 30 min; confirmed at 10 min → kept; never confirmed → restored without `Skip`), `TestWatchdogServiceWontStop` (WaitStopped error → no Replace, Pending kept, error returned); service `TestOnRelayReadyCalled`.
- [ ] **Step 2: E2E** (`internal/e2e/update_test.go`, real relay with `UpdatesDir`, real `Client`, fake Files/SCM): `TestE2EUpdateBadSignature` (manifest signed by another key → `ErrBadSignature`; the relay saw no request for `helper.exe`), `TestE2EUpdateApplied` (good manifest and exe → `helper.new.exe` content equals the served file; watchdog started with `helper.old.exe`).
- [ ] **Step 3–5:** run `go test ./internal/update ./internal/service ./internal/e2e` → FAIL; implement; run `go test ./... && go vet ./...` and the linux vet → PASS; `.\scripts\build.ps1` → `bin\helper.exe` ≤ 12 MB.
- [ ] **Step 6: Docs.** README: release key (create with `release-key.ps1`, keep offline with a backup; losing it means no more updates, leaking it means anyone can push code to every installed client — spec §6), publishing (`build.ps1 -Release -Version x.y.z`, upload `helper.exe` first, then `manifest.json`, to the relay's `--updates` folder), what clients see (activity log line), the supporter's view (connect shows the helper version), and the smoke test: install 1.0.0, publish 1.0.1, restart the service → updated within ~3 min (`connect` shows 1.0.1, activity log line); publish 1.0.2 whose `helper.exe` is a renamed `supporter.exe` with a valid manifest → back on 1.0.1 within ~3 min, `helper.bad.exe` present, 1.0.2 not tried again; publish a manifest signed with another key → nothing happens. Follow-ups: close the M2 item about gating `cancel` on a capability; note Decision 5's power-loss gap and that M3a installs are reinstalled once.
- [ ] **Step 7: Commit** `feat(update): service updates with watchdog rollback; e2e and docs`. Do not push; the controller pushes after the final review.
