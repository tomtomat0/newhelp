# RemoteHelp M3a (install and permanent access) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `helper.exe` installs like a normal app, and a client who agrees once lets the supporter's agent reconnect by name (`connect("Müller office")`) with nobody at the PC, while a tray icon, a banner, a summary at login and a no-admin "turn off" keep the client informed and in control.

**Architecture:** One `helper.exe` with roles (`install`, `uninstall`, `service`, `agent`, one-time default). The service (LocalSystem) keeps a signed device connection to the relay, runs permanent sessions through the existing `helper.Serve` after a new pinned-key handshake in `internal/secure`, and talks over a per-session named pipe (`internal/link` messages) to the session part (`agent` role), which owns the tray, banner, prompts, screen capture and summary. Everything that needs SCM, WTS, Program Files, registry or pipes sits behind small interfaces in portable packages; the Windows implementations are thin and covered by the README smoke test.

**Tech Stack:** Go 1.27.4; `golang.org/x/sys/windows` (+ `svc`, `svc/mgr`, `registry`); `crypto/ed25519`, `crypto/ecdh`, `crypto/hkdf`; `golang.org/x/crypto/{chacha20poly1305,scrypt}` (already required); existing `coder/websocket`, MCP go-sdk. No new modules.

**Spec:** `docs/superpowers/specs/2026-11-25-remotehelp-m3-permanent-access-design.md` §5.1–5.6, 5.8, 5.9 (binding; *(Ruling)* items are decided), main spec `docs/superpowers/specs/2026-11-20-remote-support-design.md` §7.2, §7.3, §8, M2 plan `docs/superpowers/plans/2026-11-24-remotehelp-m2-window-and-tools.md`, follow-ups `docs/superpowers/2026-11-20-m1-followups.md`.

## Global Constraints

- No new Go modules (`go.mod` require list unchanged). No cgo. `helper.exe` ≤ 12 MB (check after `.\scripts\build.ps1`).
- Everything the client/helpee sees is German and English (`internal/i18n`, Windows display language, fallback English), including tray tooltips, menus, dialogs, Start menu entry names and the service description. Agent-facing tool text and the supporter CLI: English only.
- Text from the supporter or agent shown to the client goes through `printable()` and is cut (80 runes; `pc_name` 40 runes).
- Windows 10 1809+ and 11. Outbound WebSocket/HTTPS to the relay only.
- The agent can never turn permanent access on alone (human confirmation in the supporter tool, then the client's Allow), never chooses the mode, and cannot remove devices (CLI only).
- No hidden access: while permanent access is on, every interactive session has the tray icon; a connected session shows the banner when someone is logged in; sessions the client may have missed get a summary at the next login.
- Turning off needs no admin rights (any user at the PC, via the pipe); uninstalling needs admin rights.
- `%ProgramData%\RemoteHelp` = `device.DataDir()` (volume from `GetSystemWindowsDirectory`, never the environment). `device.json`, `session.lock`, `summaries.json` carry the DACL `D:P(A;;FA;;;SY)(A;;FA;;;BA)` (no Users access); `activity.log` keeps its M2 rules.
- Tests pass without admin rights: `go test ./...`, `go vet ./...`, and `$env:GOOS='linux'; go vet ./internal/proto ./internal/secure ./internal/transport ./internal/relay ./internal/helper ./internal/link ./internal/device ./internal/service ./internal/install ./internal/agent ./internal/supporter/... ./cmd/relay ./cmd/supporter; Remove-Item Env:GOOS`. SCM, WTS, CreateProcessAsUser, Program Files, HKLM and pipe security sit behind interfaces with in-process fakes; tests that touch real Windows APIs only do what a standard user may (or `t.Skip` with the reason).
- If `go` is not on PATH: `$env:Path = "C:\Program Files\Go\bin;$env:Path"`.
- Messages fit their channel: `secure.MaxPlaintext` (4 MiB) on the session; pipe frames ≤ 8 MiB.
- Commit after each task on `main`; every message ends with a blank line and `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Do not push.

## Decisions made for M3a (owner unattended; recorded for review)

1. **Who writes the device state:** the elevated one-time helper creates the device identity and writes `device.json` at setup, then installs and starts the service (spec says "the service creates"). Both run with admin rights; one code path fewer. Cost if wrong: none for security; moving it into the service later is local to `install.Pair`.
2. **Device identity reuse:** re-pairing with the *same* supporter key keeps device ID and key (relay registration becomes an idempotent upsert); pairing with a *different* supporter creates a new ID and key and asks the relay (signed with the old key) to forget the old ID. Cost if wrong: an old supporter would keep seeing the device online.
3. **Relay devices live in `devices.json`** next to `accounts.json` (`--devices`, default same folder), written only by `relay serve`; `adduser` never touches it, so a running relay can't overwrite a new account. Cost: one more file to back up.
4. **Device sessions use a fresh WebSocket:** the device's control socket (`/v1/device`) only carries presence and `incoming` tokens; each session opens `/v1/device/session?token=…` (single use, 30 s). Cost if wrong: one extra connection per session.
5. **Pinned handshake layout** is fixed in Task 1 (supporter speaks first; transcript hash is the HKDF salt; role-labelled signatures). Cost if wrong: a protocol version bump (`RHP2`).
6. **"Someone else is connected" is sent after the pinned handshake** as an authenticated `error` reply to `start`, so a relay can neither fake nor read it.
7. **Session lock:** `session.lock`, opened with share mode 0 and DACL SY+BA only. The one-time helper takes it when a supporter has joined its code (after the handshake, before the Allow prompt) and releases it when that session ends; it never holds it while only showing a code. If the lock is taken at that moment it refuses the code session with "someone else is connected to this PC", shows `busy_permanent`, and the helpee can get a new code once the other session ends. `--no-admin` runs skip the lock. *(Controller ruling at plan review, replacing "hold from first code until exit": a helper window left open must not block unattended reconnects.)* Cost if wrong: a code read out while a permanent session runs fails once.
8. **Pipe:** fixed name `\\.\pipe\RemoteHelp.<sessionID>`, overlapped handles wrapped with `os.NewFile`, frames = 4-byte big-endian length + JSON envelope. Service accepts a client only if its process is in that session and its image is the installed `helper.exe`; the session part accepts the server only if the server PID is the RemoteHelp service's PID (SCM). Pipe-name squatting is then denial of service only; the service retries creating it every 30 s.
9. **Presence facts:** logged-in user and locked state come from WTS (session-change events plus `WTSSessionInfoEx` at start); idle seconds come from the session part (`GetLastInputInfo`, reported every 30 s); `-1` when no session part runs.
10. **"Wasn't there" rule (5.5):** a summary is kept unless an unlocked session part in the console session was connected for ≥ 75 % of the session *and* at its end. Pending summaries: `summaries.json`, at most 20 sessions × 200 lines (oldest dropped), shown to the first session part with an unlocked console, removed on OK.
11. **Allow after a client End (60 min ruling):** asked in the console session's part. Logged in but locked, or no part connected → denied at once (no invisible 2-minute wait). Nobody logged in → unattended as usual.
12. **Screen view in a permanent session** starts as the setup tick box for each session; the person at the PC can switch it off and on again (banner check box). Nobody logged in / locked → `nobody is logged in` / `the screen is locked` errors before the screen-view check.
13. **Turn-off order:** delete `device.json` first (so nothing can reconnect even if later steps fail), end the running session ("permanent access turned off"), ask the relay to forget (10 s, best effort), log, tell parts `off`, remove the turn-off shortcut, delete the service. A relay that missed the forget keeps listing the device as offline until `supporter devices remove`.
14. **Start menu:** shortcuts made with a PowerShell `WScript.Shell` call (no COM bindings). `RemoteHelp.lnk` (one-time helper) at install; the turn-off entry at setup, removed at turn-off, named "RemoteHelp – Zugriff beenden" (de) or "RemoteHelp – Turn off access" (en) by the setup language (the spec's ":" and "/" are not allowed in file names).
15. **Install replaces the program file** when its SHA-256 differs from the running exe (stopping the service first, starting it again after). Uninstall self-elevates, then finishes from a `%TEMP%` copy that deletes the program folder and schedules its own deletion at reboot (`MoveFileEx(DELAY_UNTIL_REBOOT)`).
16. **Supporter key:** `%APPDATA%\RemoteHelp\supporter.key`, the 32-byte seed under DPAPI (current user); non-Windows supporters keep it unprotected with 0600. `key export` writes one passphrase-protected bundle (key + paired devices): scrypt N=32768 r=8 p=1 → ChaCha20-Poly1305; passphrase ≥ 10 characters, read without echo on Windows (`SetConsoleMode`), plain line elsewhere (no `x/term`).
17. **Human confirmation of `request_permanent_access`** is a Yes/No message box with No as default (not the approval dialog). Cost if wrong: less room for text; swap for `showApproval`.
18. **`pc_name`:** printable, trimmed, 1–40 runes, unique per supporter (case-insensitive); refused before anyone is asked. `connect` resolves: 8-digit code, then device ID, then name.
19. **End reasons:** the person at the PC ending a permanent session sends `ended at the PC`; turn-off sends `permanent access turned off`. One-time sessions keep `helper closed`.
20. **Backoffs:** device connection 1 s doubling to 60 s; "unknown device" from the relay → 10 min. Session-part restart 2 s doubling to 5 min, reset after 10 min running. Supporter waits 150 s for hello from a device (the PC's Allow prompt has 120 s).
21. **Displayed supporter name** in permanent sessions comes from the pairing stored at setup, not from the relay account name at reconnect.
22. **Tray icons:** stock icons (no icon resource yet): `IDI_APPLICATION` while permanent access is on, `IDI_INFORMATION` while connected (as M2).
23. **Service config:** name `RemoteHelp`, `"C:\Program Files\RemoteHelp\helper.exe" service`, LocalSystem, automatic start, accepts session-change; recovery: restart after 5 s, 30 s, 60 s, reset after 1 day, `SetRecoveryActionsOnNonCrashFailures(true)` (a service that stops with an error exit code is restarted too).
24. **Relay HTTP device endpoints** share the supporter per-IP attempt limit (20/min); device auth failures count too.

## Review Focus

1. The PC restarts, the user logs off, locks, or switches user in the middle of a permanent session → the service keeps the session (scripts run in session 0), screenshots give the precise error, the session part comes back at the next logon, and a summary is shown. (Task 8 `TestPartGoneMidSessionSummary`, `TestServiceLockedScreen`.)
2. A relay that swaps keys, replays an old handshake, hands a device session to the wrong supporter, or answers for an offline device → a clear error and nothing runs. (Task 1 `TestPinnedRelaySwapsKeys`, `TestPinnedDeviceIDBound`; Task 3 `TestSupporterDeviceNotOwned`; Task 12 `TestE2ESwappedDeviceKey`.)
3. Turn-off while a session runs, or while the relay is unreachable → the session ends at once, the state is gone first, nothing can reconnect, and the client is told it worked. (Task 8 `TestTurnOffDuringSession`, `TestTurnOffRelayDown`.)
4. Two connections at once (permanent reconnect while the one-time helper is open, a second reconnect, a second supporter socket) → "someone else is connected to this PC", no hang, the lock is released afterwards. (Task 3 `TestDeviceSecondSupporterBusy`; Task 8 `TestServiceRefusesWhenLocked`; Task 12 `TestE2EBusy`.)
5. A hostile standard user on the client PC: connects another program to the pipe, squats the pipe name, pre-creates `ProgramData\RemoteHelp`, reads `device.json`, or holds `session.lock` open → refused / no access / not possible. (Task 2 `TestStoreRefusesUntrustedFolder`, `TestStateFileDACL`, `TestLockFileDACL`; Task 9 `TestPipeRejectsOtherImage`, `TestPipeDACL`, `TestDialPipeChecksServer`.)

---

### Task 1: Pinned-key handshake in `internal/secure`

**Files:**
- Create: `internal/secure/pinned.go`, `internal/secure/pinned_test.go`
- Modify: `internal/secure/channel.go` (factor `newChannel`; package doc mentions both handshakes)

**Interfaces — Produces:**
```go
var ErrPeerKey = errors.New("the other side's key does not match the pairing")
// device = RoleHelper, supporter = RoleSupporter. On error the caller still owns c.
func PinnedHandshake(ctx context.Context, c transport.MsgConn, role Role, deviceID [16]byte, own ed25519.PrivateKey, peer ed25519.PublicKey) (*Channel, error)
func newChannel(c transport.MsgConn, role Role, secret, salt []byte) (*Channel, error) // HKDF-SHA256 per direction; Handshake uses salt nil
```
Layout (document it in `pinned.go`; malformed message → `errors.New("secure: bad handshake message")`; any signature failure, or an all-zero X25519 result, → `ErrPeerKey`):
```
M1 supporter→device  37 B:  "RHP1" | 0x01 | eS[32]                  (X25519 ephemeral, crypto/ecdh)
M2 device→supporter 101 B:  "RHP1" | 0x02 | eD[32] | sigD[64]
M3 supporter→device  69 B:  "RHP1" | 0x03 | sigS[64]
TH   = SHA-256("rh-pinned-v1\x00" | deviceID[16] | supporterPub[32] | devicePub[32] | eS | eD)
sigD = Ed25519(deviceKey,    "rh-pinned-v1 device\x00"    | TH)   checked by the supporter before it sends M3
sigS = Ed25519(supporterKey, "rh-pinned-v1 supporter\x00" | TH)   checked by the device before it returns
keys = HKDF-SHA256(secret = X25519(own e, peer e), salt = TH, info = "rh helper->supporter" / "rh supporter->helper", 32 B)
```
Each side puts its *pinned* view of both public keys into TH (own public from `own.Public()`).

- [ ] **Step 1: Tests:** `TestPinnedHandshake` (both sides over `transport.Pipe`, a message each way decrypts); `TestPinnedWrongDeviceKey` (supporter pins another device key → supporter `ErrPeerKey`, M3 never sent); `TestPinnedWrongSupporterKey` (device pins another supporter key → device `ErrPeerKey`); `TestPinnedRelaySwapsKeys` (a middle runs its own handshakes with fresh ephemerals and its own Ed25519 keys towards each side → both `ErrPeerKey`); `TestPinnedReplay` (M2 recorded from one run replayed in a second run → `ErrPeerKey`); `TestPinnedReflection` (device's sigD sent back as M3 → `ErrPeerKey`); `TestPinnedDeviceIDBound` (different IDs on the two sides → `ErrPeerKey`); `TestPinnedMalformed` (wrong magic, type byte, length ±1, all-zero eD → error, no panic); existing PAKE tests unchanged.
- [ ] **Step 2–4:** run `go test ./internal/secure` → FAIL; implement; run → PASS.
- [ ] **Step 5: Commit** `feat(secure): pinned-key handshake for permanent sessions`

### Task 2: Device state, session lock, supporter key and device list

**Files:**
- Create: `internal/device/state.go`, `store.go`, `store_windows.go`, `store_other.go`, `protect_windows.go`, `protect_other.go`, `lock_windows.go`, `lock_other.go`, `datadir_windows.go`, `datadir_other.go` (+ `state_test.go`, `store_windows_test.go`, `lock_windows_test.go`)
- Create: `internal/supporter/keys.go`, `keys_windows.go`, `keys_other.go`, `devices.go` (+ `keys_test.go`, `devices_test.go`)
- Modify: `internal/helper/activitylog_windows.go` (`ActivityLogDir` returns `device.DataDir()`)

**Interfaces — Produces:**
```go
package device
func DataDir() string                                    // moved from helper.ActivityLogDir
const DataDirSDDL = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)" // = M2 logDirSDDL
const FileSDDL    = "D:P(A;;FA;;;SY)(A;;FA;;;BA)"
var ErrNoState = errors.New("permanent access is not set up")
type Pairing struct { SupporterName string `json:"supporter_name"`; SupporterKey ed25519.PublicKey `json:"supporter_key"`; ScreenAway bool `json:"screen_away"`; Paired time.Time `json:"paired"` }
type State struct {
    DeviceID string             `json:"device_id"`            // 32 lowercase hex
    Key      ed25519.PrivateKey `json:"-"`                    // file: "key" = base64(Protect(seed))
    RelayURL string             `json:"relay_url"`
    Lang     string             `json:"lang"`
    Pairing  *Pairing           `json:"pairing,omitempty"`
    LastClientEnd time.Time     `json:"last_client_end,omitempty"`
}
func NewIdentity() (id string, key ed25519.PrivateKey, err error)
func ParseID(id string) ([16]byte, error)
type Protector interface { Protect([]byte) ([]byte, error); Unprotect([]byte) ([]byte, error) }
func MachineDPAPI() Protector                            // CryptProtectData, CRYPTPROTECT_LOCAL_MACHINE|UI_FORBIDDEN
type Store interface { Load() (State, error); Save(State) error; Delete() error }
type FileStore struct { Dir string; Protect Protector; SDDL, DirSDDL string; Trusted func(sid string) bool } // zero SDDLs/Trusted = production values
func NewFileStore() *FileStore                           // DataDir(), MachineDPAPI()
type JSONStore interface { SaveJSON(name string, v any) error; LoadJSON(name string, v any) error } // LoadJSON: missing file = ErrNoState
// *FileStore implements JSONStore with the same safe write (used for summaries.json)
type Lock interface { TryLock() (release func(), ok bool, err error) }
func NewFileLock(dir, sddl string) Lock                  // session.lock; sddl "" = FileSDDL; makes/checks dir exactly like FileStore.Save
```
File `device.json` = `{"v":1,"device_id","key","relay_url","lang","pairing","last_client_end"}`. `Save`: folder made with `DirSDDL` if missing, else it must be a real folder (no reparse point) owned by a `Trusted` SID (Administrators/SYSTEM), then temp file `device.json.<rand>.tmp` created with `SDDL`, `FlushFileBuffers`, `MoveFileEx(REPLACE_EXISTING|WRITE_THROUGH)`. The non-Windows files return `errors.New("device: Windows only")` (they exist for `GOOS=linux vet`).

```go
package supporter
func KeyPath() string; func DevicesPath() string         // next to ConfigPath()
func LoadOrCreateKey() (ed25519.PrivateKey, error)       // DPAPI user scope on Windows
func Fingerprint(pub ed25519.PublicKey) string           // first 16 hex of SHA-256(pub), grouped "ab12 cd34 …"
func ExportKey(w io.Writer, pass []byte) error            // bundle: key + devices
func ImportKey(r io.Reader, pass []byte, force bool) error // ErrKeyExists if a different key exists and !force
var ErrWrongPassphrase, ErrKeyExists, ErrNoSuchDevice, ErrNameTaken error
type Device struct { ID string `json:"id"`; Name string `json:"name"`; PublicKey ed25519.PublicKey `json:"public_key"`; Paired time.Time `json:"paired"` }
type DeviceList struct{ … }                               // devices.json {"devices":[…]}, 0600, temp+rename like SaveConfig
func LoadDevices() (*DeviceList, error)                   // missing file = empty
func (l *DeviceList) All() []Device; Find(target string) (Device, error); Put(d Device) error; Remove(id string) error
func CleanPCName(s string) (string, error)                // printable, trimmed, 1–40 runes
```
Export file: `{"v":1,"kdf":"scrypt","n":32768,"r":8,"p":1,"salt":b64(16),"nonce":b64(12),"box":b64}`, box = ChaCha20-Poly1305(scrypt(pass, salt, 32), nonce, JSON `{"seed":b64,"devices":[…]}`, additional data `"rh-supporter-export-v1"`).

- [ ] **Step 1: Tests (device):** `TestNewIdentity` (32 hex, 64-byte key, two calls differ); `TestStoreRoundTrip` (temp dir, `Trusted` adds the test user, SDDL adds the test user; Save/Load equal; file contains no base64 of the raw seed (fake XOR protector)); `TestStoreMissingIsErrNoState`; `TestStoreDelete`; `TestStoreRefusesUntrustedFolder` (`Trusted` returns false → Save error, no file written); `TestStateFileDACL` (production `FileSDDL` → DACL protected with exactly SY and BA ACEs, read via `GetNamedSecurityInfo`; test may only check, not reopen); `TestDPAPIRoundTrip` (machine scope, no admin needed); `TestLockExclusive` (second `TryLock` → `ok=false`; after release → ok); `TestLockFileDACL` (lock file DACL is `FileSDDL` + test SID only in the test variant; production variant asserted on a fresh file).
- [ ] **Step 2: Tests (supporter):** `t.Setenv("APPDATA", dir)` in all. `TestKeyCreatedOnce`; `TestKeyFileProtected` (Windows: file bytes ≠ seed); `TestExportImportRoundTrip` (key and devices equal in a fresh APPDATA); `TestImportWrongPass` (`ErrWrongPassphrase`); `TestImportRefusesDifferentKey` (`ErrKeyExists`; with force → replaced); `TestExportShortPass` (9 characters → error); `TestDeviceListFind` (by ID; by name case-insensitively; unknown → `ErrNoSuchDevice`); `TestDeviceListNameTaken` (same name, other ID → `ErrNameTaken`; same ID → replaced); `TestCleanPCName` (`"  Müller office\x1b\u202e "` → `"Müller office"`; 50 runes → 40; `"\x00"` → error).
- [ ] **Step 3–5:** run `go test ./internal/device ./internal/supporter ./internal/helper` → FAIL; implement; run → PASS (activity log tests unchanged).
- [ ] **Step 6: Commit** `feat(device,supporter): device state, session lock, supporter key and device list`

### Task 3: Relay device registry, device connection and device sessions

**Files:**
- Create: `internal/relay/devices.go`, `devices_test.go`, `device_server.go`, `device_client.go`, `device_server_test.go`
- Modify: `internal/relay/server.go` (`Options`, `Handler`, `handleSupporter` branches on `device=`), `cmd/relay/main.go` (`--devices FILE`, default `devices.json` beside `--db`)

**Interfaces — Produces:**
```go
type Options struct { …; Devices *Devices /* nil: device endpoints 404 */; DeviceAnswerTimeout, SessionTokenTTL time.Duration /* 30s, 30s */ }
const StatusUnknownDevice websocket.StatusCode = 4404 // same code as StatusNoChannel
const StatusBadDeviceKey = 4403; StatusDeviceBusy = 4409; StatusDeviceOffline = 4410
// The device clients map 4404 to ErrUnknownDevice (device side) / ErrNoSuchDevice (supporter side), not ErrNoSuchChannel.
var ErrUnknownDevice, ErrBadDeviceKey, ErrNoSuchDevice, ErrDeviceBusy, ErrDeviceOffline, ErrDeviceTaken error
type DeviceRecord struct { ID string `json:"id"`; PublicKey []byte `json:"public_key"`; Account string `json:"account"`; Name string `json:"name"`; Registered, LastSeen time.Time }
func LoadDevices(path string) (*Devices, error)
func (d *Devices) Put(rec DeviceRecord) error   // ErrDeviceTaken if the ID belongs to another account; same account = replace
func (d *Devices) Get(id string) (DeviceRecord, bool); List(account string) []DeviceRecord
func (d *Devices) Delete(account, id string) error; Forget(id string) error; Seen(id string, t time.Time) error
// clients
type DeviceConn struct{ … }
func DialDevice(ctx context.Context, baseURL, deviceID string, key ed25519.PrivateKey) (*DeviceConn, error)
func (d *DeviceConn) Next(ctx context.Context) (token string, err error) // ErrUnknownDevice when the relay drops the registration
func (d *DeviceConn) Close() error
func DialDeviceSession(ctx context.Context, baseURL, token string) (conn transport.MsgConn, supporterAccount string, err error)
func DialSupporterDevice(ctx context.Context, baseURL, apiToken, deviceID string) (transport.MsgConn, error)
type API struct { BaseURL, Token string; HTTP *http.Client }  // ws(s):// base mapped to http(s)://
type DeviceStatus struct { ID, Name string; Online bool; LastSeen time.Time }
func (a API) RegisterDevice(ctx context.Context, id string, pub ed25519.PublicKey, name string) error
func (a API) ListDevices(ctx context.Context) ([]DeviceStatus, error)
func (a API) RemoveDevice(ctx context.Context, id string) error
func ForgetDevice(ctx context.Context, baseURL, id string, key ed25519.PrivateKey) error
```
Wire formats (JSON; base64 = std with padding):
- `POST /v1/devices` (Bearer) `{"id","public_key","name"}` → 204; 400 bad body (id not 32 hex, key not 32 bytes, name empty or > 40 runes); 401; 409 taken; 429.
- `GET /v1/devices` (Bearer) → `{"devices":[{"id","name","online","last_seen"}]}`. `DELETE /v1/devices/{id}` (Bearer) → 204 / 404; closes the device's control socket with 4404.
- `POST /v1/device/forget` `{"id","time","sig"}`, sig = Ed25519 over `"rh-device-forget-v1\x00" + id + "\x00" + time` (RFC 3339 UTC); accepted if |now − time| ≤ 5 min → 204; else 401; unknown → 404.
- WS `/v1/device`: relay → `{"type":"challenge","nonce":b64(32 random)}`; device → `{"type":"auth","device":id,"sig":b64}` over `"rh-device-auth-v1\x00" + id + "\x00" + nonce`; relay → `{"type":"ready"}` or close 4404 / 4403. A newer authenticated socket replaces the older one. Relay → `{"type":"incoming","token":base64url(16 random)}` per supporter. `Seen` is written at auth and at close.
- WS `/v1/device/session?token=T` (single use, `SessionTokenTTL`): both ends get `{"type":"paired","supporter":<account name>}`, then binary forwarding exactly as code channels (same `forward`, `keepAlive`).
- WS `/v1/supporter?device=ID` (Bearer): not this account's → 4404; offline → 4410; another supporter pending or joined for the device → 4409; device doesn't open its session socket within `DeviceAnswerTimeout` → 4410.

- [ ] **Step 1: Tests:** `TestDevicesRoundTrip` (Put/Get/List/Delete/Forget/Seen survive reload); `TestDevicePutTakenByOtherAccount`; `TestRegisterListRemove` (+ 400/401 cases); `TestDeviceAuth` (good → `ready`, online in list; unregistered → `ErrUnknownDevice`; wrong key → `ErrBadDeviceKey`); `TestSupporterDeviceSession` (supporter dials, device gets token, opens session, both see `paired` with the account name, bytes both ways); `TestSupporterDeviceNotOwned` (`ErrNoSuchDevice`); `TestDeviceOffline`; `TestDeviceSecondSupporterBusy`; `TestDeviceNoAnswer` (answer timeout 100 ms → `ErrDeviceOffline`); `TestSessionTokenSingleUse`; `TestRemoveClosesDeviceSocket` (`Next` → `ErrUnknownDevice`); `TestForgetSigned` (valid → gone; 6 min skew → 401; other key → 401); `TestDeviceReconnectReplacesOld`; `TestLastSeenPersisted`; code-channel tests unchanged.
- [ ] **Step 2–4:** run `go test ./internal/relay ./cmd/relay` → FAIL; implement; run → PASS. **Step 5: Commit** `feat(relay): device registry, device connection and device sessions`

### Task 4: Protocol and helper session for permanent access; classifier module path

**Files:**
- Modify: `internal/proto/proto.go` (+ test), `internal/helper/session.go` (+ `session_test.go`), `internal/helper/text.go`, `internal/i18n/i18n.go`
- Modify: `internal/helper/classify_windows.go`, `internal/helper/exec_windows.go` (+ `classify_windows_test.go`)

**Interfaces — Produces:**
```go
// proto
const TPairRequest = "pair_request"; TPairResult = "pair_result"
type PairRequest struct { PCName string `json:"pc_name"`; SupporterKey []byte `json:"supporter_key"`; Note string `json:"note,omitempty"` }
type PairResult  struct { Allowed bool `json:"allowed"`; DeviceID string `json:"device_id,omitempty"`; DeviceKey []byte `json:"device_key,omitempty"`; ScreenAway bool `json:"screen_away,omitempty"` }
type ConsoleUser struct { Name string `json:"name"`; SID string `json:"sid"`; Profile string `json:"profile"` }
// Hello gains: Permanent bool `json:"permanent,omitempty"`; ConsoleUser *ConsoleUser `json:"console_user,omitempty"` (nil: nobody logged in);
//              Locked bool `json:"locked,omitempty"`; IdleSec int64 `json:"idle_sec,omitempty"` (-1 unknown); ScreenAway bool `json:"screen_away,omitempty"`
const ErrPCBusy = "someone else is connected to this PC"; ErrNobodyLoggedIn = "nobody is logged in"
const ErrScreenLocked = "the screen is locked"; ErrNobodyAtPC = "nobody is at the PC"
const ReasonEndedAtPC = "ended at the PC"; ReasonTurnedOff = "permanent access turned off"
// helper
type Presence int; const ( PresenceUser Presence = iota; PresenceLocked; PresenceNobody )
type EndReason string; func (r EndReason) Error() string  // cancel Serve's ctx with this cause to send it as end's reason
// Deps gains: Pair func(ctx context.Context, supporter string, r proto.PairRequest) (proto.PairResult, error) // nil: refused
//             Presence func() Presence                                                                       // nil: PresenceUser
// new ActivityKind after ActModeSupervised: ActPermanentOn (detail: supporter name)
func ActivityLine(lang string, mode proto.Mode, kind ActivityKind, detail string) (string, bool) // exported activityText; ActConnected/ActEnded use log_started/ended texts
```
Session rules: `pair_request` is a request on the worker (busy rules, `cancel` cancels its ctx); no approval in either mode; `Deps.Pair == nil` → `error{"permanent access cannot be set up from this helper"}`; `SupporterKey` not 32 bytes → `error{"invalid supporter key"}`; Pair error → `error{"setup failed: …"}`; `Allowed` → `Activity(ActPermanentOn, supporter)`. `screenshot`: Presence nobody → `ErrNobodyLoggedIn`, locked → `ErrScreenLocked`, both before `ScreenViewOn`. `ask_screen_view`: nobody or locked → `error{ErrNobodyAtPC}` at once, no activity line. Every place that sends `end{helper closed}` because ctx ended uses `context.Cause(ctx)` when it is an `EndReason`.

i18n (en / de): `act_permanent_on` "Permanent access set up for %s" / "Dauerhafter Zugang für %s eingerichtet".

Classifier: `runPowerShell` gains `env []string` (nil = inherit). The classifier passes the environment with `PSModulePath` (case-insensitive key) replaced by `systemModulePath() = <GetSystemDirectory>\WindowsPowerShell\v1.0\Modules;<FOLDERID_ProgramFiles>\WindowsPowerShell\Modules`, and its bootstrap starts with `$env:PSModulePath='<same value>';` (Windows PowerShell may add the user's Documents path at start-up).

- [ ] **Step 1: Tests:** proto round-trips for PairRequest/PairResult and a Hello with every new field (`idle_sec` -1 survives); session: `TestPairRequestAllowed` (fake Pair gets supporter name and request; reply `pair_result`; activity `ActPermanentOn`), `TestPairRequestNoPair`, `TestPairRequestBadKey`, `TestPairRequestCancelled` (`cancel` → Pair's ctx done → `error{stopped by the supporter}`), `TestScreenshotNobody` / `TestScreenshotLocked` (Capture and ScreenViewOn not called), `TestAskScreenViewNobody` (answered at once, UI not asked), `TestEndReasonFromCause` (ctx cancelled with `EndReason(proto.ReasonEndedAtPC)` → `end{reason:"ended at the PC"}`; plain cancel → `helper closed`); classifier: `TestClassifierEnvSystemOnly` (unit: env builder drops a user `PSModulePath`), `TestClassifierModulePathReal` (Windows: run the classifier's PowerShell with a script printing `$env:PSModulePath` → every entry starts with the system directory or Program Files).
- [ ] **Step 2–4:** run `go test ./internal/proto ./internal/helper` → FAIL; implement; run `go test ./... && go vet ./...` → PASS. **Step 5: Commit** `feat(proto,helper): pairing request, presence, end reasons; system-only PSModulePath for the classifier`

### Task 5: Supporter client: pairing, device connections, device list

**Files:**
- Modify: `internal/supporter/client.go`, `manager.go`, `requests.go`, `approval.go`, `approve_windows.go`, `approve_other.go`, `feed.go`, `client_test.go`, `control_test.go`
- Create: `internal/supporter/permanent.go`, `permanent_test.go`
- Modify every `Approver` fake: `internal/supporter/mcpserver/server_test.go`, `internal/e2e/e2e_test.go`, `cmd/supporter/repl_test.go`

**Interfaces — Consumes:** Task 1 `PinnedHandshake`, Task 2 `DeviceList`/`LoadOrCreateKey`/`CleanPCName`, Task 3 clients, Task 4 proto. **Produces:**
```go
type PermanentRequest struct { SessionID, Computer, PCName, Note string }
// Approver gains: ConfirmPermanent(ctx context.Context, r PermanentRequest) (bool, error)
//   Windows: message box "Set up permanent access to <Computer> (session <id>) as \"<PCName>\"?\n\nAgent's note: …\n\nThe helpee will be asked too.\nYes = set up, No = cancel", MB_DEFBUTTON2; other OS: askTTY default No.
type Client struct { …; Key ed25519.PrivateKey; Devices *DeviceList }
var ErrNotConfirmed, ErrPermanentDenied, ErrNotSupported, ErrPCBusy, ErrPCRefused error
// ErrPCRefused: the PC closed the connection before hello (pairing replaced or turned off)
func (c *Client) ConnectDevice(ctx context.Context, d Device) (*Session, error) // DialSupporterDevice → PinnedHandshake(RoleSupporter) → same start/hello as Connect (factored into c.start); hello wait 150 s
func (s *Session) RequestPermanent(ctx context.Context, pcName, note string) (Device, proto.PairResult, error)
type DeviceInfo struct { ID, Name string; Online bool; LastSeen time.Time; Registered bool }
func (m *Manager) Connect(ctx context.Context, target string) (string, proto.Hello, error) // code | device ID | device name
func (m *Manager) RequestPermanent(ctx context.Context, id, pcName, note string) (Device, proto.PairResult, error)
func (m *Manager) Devices(ctx context.Context) ([]DeviceInfo, error) // local list merged with relay status; relay error → local list + error
func (m *Manager) RemoveDevice(ctx context.Context, target string) error // relay DELETE (404 ignored), then local Remove
```
`RequestPermanent` order: `CleanPCName` and name uniqueness → `ConfirmPermanent` → `exchange` `pair_request` (busy token, audit op `"pair"`, feed op `"pair"`) → not allowed → `ErrPermanentDenied`; allowed → `Devices.Put` → `API.RegisterDevice`; a register error is returned wrapped as "the PC is set up, but the relay did not register it (run request_permanent_access again): …". Helper error `unknown message type` → `ErrNotSupported`. A device session answering `start` with `error{ErrPCBusy}` → `ErrPCBusy`.

- [ ] **Step 1: Tests:** (real relay via `httptest`, a device goroutine running `DialDevice` → `DialDeviceSession` → `PinnedHandshake` → `helper.Serve` with an allowing UI) `TestRequestPermanentFlow` (approver asked with the cleaned name; Pair fake gets the supporter's public key; local list and relay list have the device; result's ScreenAway passed through; audit line op `pair`), `TestRequestPermanentNotConfirmed` (no `pair_request` sent), `TestRequestPermanentDenied` (nothing stored), `TestRequestPermanentNameTaken` (refused before the approver), `TestRequestPermanentOldHelper`, `TestConnectDeviceByName` (`"müller OFFICE"` → session with `Permanent`), `TestConnectTargetResolution` (8 digits → code path; ID; unknown → `ErrNoSuchDevice` whose text lists the known names), `TestConnectDeviceWrongKey` (`secure.ErrPeerKey`), `TestConnectDeviceBusy`, `TestConnectDeviceRefused` (device closes after handshake → `ErrPCRefused`), `TestDevicesMerge` (online/last seen; local-only → `Registered:false`; relay down → local list and an error), `TestRemoveDevice` (relay 404 → still removed locally).
- [ ] **Step 2–4:** run `go test ./internal/supporter/...` → FAIL; implement; run `go test ./... && go vet ./...` → PASS. **Step 5: Commit** `feat(supporter): pairing, connect by device, device list and removal`

### Task 6: Supporter MCP tools and CLI

**Files:**
- Modify: `internal/supporter/mcpserver/server.go`, `server_test.go`, `errors_test.go`
- Modify: `cmd/supporter/main.go`; Create: `cmd/supporter/devices.go`, `devices_test.go`, `passphrase_windows.go`, `passphrase_other.go`

**Interfaces — Consumes:** Task 5. **Produces (agent-facing text, exact):**
- `connect{code}`: `code` description "the 8-digit code the helpee read out, or the name or ID of a PC with permanent access (see list_devices)". Output adds `permanent`, `console_user{name,sid,profile}`, `locked`, `idle_sec`, `screen_away`. For permanent sessions the text adds: "Permanent session: scripts run as SYSTEM, so HKCU and $env:USERPROFILE are SYSTEM's. " then either "Nobody is logged in." or "Logged in: <name> (SID <sid>, profile <profile>; screen locked|unlocked; idle <n> min). Use Registry::HKEY_USERS\<sid> for their registry." and "Screen view while away: allowed|not allowed."
- `request_permanent_access{session, pc_name, note?}`: "Ask to set up permanent access to this PC, so you can connect later by name with nobody at the PC. The human supporter confirms first, then the helpee must allow it in the helper window (2 min). pc_name is your label for the PC, such as \"Müller office\" (at most 40 characters, unique)." Success text: "Permanent access set up as \"<name>\" (device <id>). Screen view while away: allowed|not allowed. Connect later with connect(\"<name>\")."
- `list_devices{}` → `{devices:[{id,name,online,last_seen,registered}]}`; text one line per device `<name>  online|offline (last seen 2026-11-26 14:02)  <id>`; "No PCs with permanent access." when empty.
- Error texts: `ErrNotConfirmed` "The supporter did not confirm permanent access."; `ErrPermanentDenied` "The helpee did not allow permanent access."; `ErrNotSupported` "This helper is too old for permanent access; ask the helpee to download the current helper.exe."; `ErrPCBusy` "Someone else is connected to this PC. Try again later."; `relay.ErrDeviceOffline` "<name> is offline. The PC must be switched on and connected to the internet."; `relay.ErrDeviceBusy` "Another connection to this PC is being set up. Try again in a minute."; `relay.ErrNoSuchDevice` "The relay does not know this PC any more: permanent access was turned off on the PC or removed. Set it up again in a live session."; `secure.ErrPeerKey` "The PC's key does not match the pairing. Do not trust this connection; tell the human supporter."; `ErrPCRefused` "The PC refused the connection; its permanent access may have been turned off or replaced."; `ErrDenied` on a device session "The person at the PC did not allow the session (they ended a session less than an hour ago)."; `ErrNoSuchDevice` "Unknown PC \"<target>\". Known: <names>."
- CLI (`usage` updated): `supporter init` also creates the key and prints `Supporter key fingerprint: <Fingerprint>`; `supporter devices` (list as above); `supporter devices remove NAME|ID` asks `Remove permanent access to "<name>"? The PC keeps RemoteHelp installed but you can no longer connect. [y/N] `; `supporter key export FILE` (passphrase twice, ≥ 10 chars, refuses to overwrite FILE); `supporter key import FILE [--force]`. `newManager` loads the key and device list. `func readPassphrase(prompt string, in io.Reader, out io.Writer) ([]byte, error)` (no echo when `in` is the Windows console).

- [ ] **Step 1: Tests:** `TestToolsListed` (12 tools; none removes devices); `TestRequestPermanentTool` (text and structured); `TestRequestPermanentToolErrors` (each mapping above); `TestListDevicesTool`; `TestConnectToolPermanentFields` (logged in: text names HKEY_USERS\<sid>; nobody: "Nobody is logged in."); `TestConnectDeviceErrors`; CLI `TestDevicesListCmd`, `TestDevicesRemoveConfirm` (`n` keeps, `y` removes), `TestKeyExportImportCmd` (mismatched second passphrase → error, nothing written), `TestInitPrintsFingerprint`.
- [ ] **Step 2–4:** run → FAIL; implement; run `go test ./... && go vet ./...` → PASS. **Step 5: Commit** `feat(mcp,supporter): request_permanent_access, list_devices, connect by name, devices and key CLI`

### Task 7: Install, uninstall and pairing setup (`internal/install`)

**Files:**
- Create: `internal/install/install.go`, `pair.go`, `system.go` (interface), `system_windows.go`, `fake_test.go`, `install_test.go`, `pair_test.go`, `system_windows_test.go`
- Modify: `cmd/helper/main.go` (subcommands `install`, `uninstall`, hidden `finish-uninstall --dir D --wait PID`), `internal/i18n/i18n.go`

**Interfaces — Consumes:** Task 2 device, Task 3 `ForgetDevice`. **Produces:**
```go
const ServiceName = "RemoteHelp"; AskTimeout = 2 * time.Minute
type ServiceState int; const ( ServiceMissing ServiceState = iota; ServiceStopped; ServiceRunning )
type UninstallEntry struct { DisplayName, DisplayVersion, Publisher, InstallLocation, DisplayIcon, UninstallString string; EstimatedSizeKB uint32 }
type System interface {
    ProgramDir() string; StartMenuDir() string          // FOLDERID_ProgramFiles\RemoteHelp; FOLDERID_CommonPrograms
    SameFile(a, b string) (bool, error)                 // SHA-256; missing b → false
    CopyFile(src, dst string) error                     // temp in dst's folder + rename
    RemoveAll(path string) error; RemoveFile(path string) error
    CreateShortcut(lnk, target, args, desc string) error // PowerShell WScript.Shell, paths passed base64 like psCommand
    SetUninstallEntry(e UninstallEntry) error; RemoveUninstallEntry() error // HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\RemoteHelp
    Service() (ServiceState, error); CreateService(exe string) error
    StartService() error; StopService(timeout time.Duration) error; DeleteService() error
}
func Windows() System
func ExePath(sys System) string                                   // ProgramDir()\helper.exe
func Install(sys System, self, version, lang string) error
func EnablePermanent(sys System, store device.Store, st device.State) error
func TurnOffShortcut(sys System, lang string) string               // StartMenuDir()\RemoteHelp – Zugriff beenden.lnk | RemoteHelp – Turn off access.lnk
type PairDeps struct {
    Sys System; Store device.Store; Self, Version, RelayURL, Lang string
    Ask func(ctx context.Context, supporter, replaces string) (allow, screenAway bool) // the setup dialog (Task 11)
    Forget func(ctx context.Context, st device.State) error // cmd/helper: relay.ForgetDevice(ctx, st.RelayURL, st.DeviceID, st.Key)
    Now func() time.Time
}
func Pair(ctx context.Context, d PairDeps, supporter string, r proto.PairRequest) (proto.PairResult, error) // the helper's Deps.Pair
func Uninstall(sys System, store device.Store, forget func(context.Context, device.State) error) error
func FinishUninstall(sys System, dir string, waitPID uint32) error
```
Pinned values: `Install` copies `self` to `ExePath` unless `SameFile` (stopping a running service first and starting it after), creates `RemoteHelp.lnk` → `ExePath` (no args, description "RemoteHelp"), entry `{DisplayName "RemoteHelp", DisplayVersion version, Publisher "RemoteHelp", InstallLocation ProgramDir, DisplayIcon ExePath, UninstallString "\"<ExePath>\" uninstall", EstimatedSizeKB size/1024}` plus `NoModify=1`, `NoRepair=1`. `CreateService`: Decision 23 values, display name "RemoteHelp", description "Dauerhafter Zugang für Ihren Helfer / Permanent access for your supporter". `EnablePermanent`: `store.Save` first, then turn-off shortcut → `ExePath agent --turn-off`, then create (if missing) or stop, then start. `Pair`: `Ask` with `AskTimeout` (no answer = deny); `replaces` = old `SupporterName` when an existing pairing has another key, else ""; deny → `{Allowed:false}` and nothing changes; allow → identity reused for the same key, new for another (old forgotten best-effort with the old key, 10 s), `Install`, `EnablePermanent` with the new pairing, result `{true, id, pub, screenAway}`. `Uninstall`: stop + delete service, forget (best effort) and `store.Delete`, remove both shortcuts and the uninstall entry; `summaries.json`, `session.lock` removed; `activity.log` kept. `cmd/helper uninstall`: elevate (`RelaunchElevated`), `Uninstall`, copy self to `%TEMP%\RemoteHelp-uninstall-<8 hex>.exe`, start it with `finish-uninstall`, exit; `FinishUninstall` waits for the PID (≤ 30 s), `RemoveAll(dir)`, schedules its own file for deletion at reboot. `cmd/helper install`: elevate, `Install`, localized message box `installed`. Until M3b adds `internal/version`, `cmd/helper` passes the version `"0.0.0"`.

i18n (en / de): `installed` "RemoteHelp is installed. You find it in the Start menu." / "RemoteHelp ist installiert. Sie finden es im Startmenü."; `uninstalled` "RemoteHelp was removed. The activity log stays in %s." / "RemoteHelp wurde entfernt. Das Aktivitätsprotokoll bleibt in %s."; `install_failed` "RemoteHelp could not be installed: %v" / "RemoteHelp konnte nicht installiert werden: %v"; `turn_off_shortcut` "RemoteHelp – Turn off access" / "RemoteHelp – Zugriff beenden".

- [ ] **Step 1: Tests (fake System recording calls in order):** `TestInstallFresh`, `TestInstallSameFileNoCopy`, `TestInstallReplacesStopsService` (stop → copy → start), `TestEnablePermanentOrder` (Save before shortcut before CreateService before StartService; German shortcut name), `TestEnablePermanentRestartsRunning`, `TestPairSameSupporterReusesIdentity`, `TestPairNewSupporterNewIdentity` (replaces = old name; Forget called with the old state), `TestPairDenied` (no System calls), `TestPairAskTimeout` (Ask sees a ctx deadline ≤ 2 min), `TestPairInstallFails` (error returned; no state saved), `TestUninstallOrder`, `TestUninstallNotPaired`, `TestFinishUninstall`; Windows real, no admin: `TestCreateShortcutReal` (`.lnk` in a temp dir; reading it back with WScript.Shell gives target and arguments), `TestSameFileReal`.
- [ ] **Step 2–4:** run `go test ./internal/install` → FAIL; implement; run `go test ./... && go vet ./...` → PASS. **Step 5: Commit** `feat(install): install, uninstall, permanent setup`

### Task 8: Service core and the session-part link (portable)

**Files:**
- Create: `internal/link/link.go`, `link_test.go`; `internal/transport/stream.go`, `stream_test.go`
- Create: `internal/service/service.go`, `device_loop.go`, `session.go`, `parts.go`, `summary.go`, `turnoff.go`, `relay.go`, `fakes_test.go`, `service_test.go`, `session_test.go`, `parts_test.go`, `summary_test.go`
- Modify: `internal/i18n/i18n.go`

**Interfaces — Consumes:** Tasks 1–4. **Produces:**
```go
package transport
func FromStream(rwc io.ReadWriteCloser, max int) MsgConn  // 4-byte big-endian length prefix; frame > max → error, conn closed
package link // pipe messages: proto.Envelope, one per frame, max 8 MiB
const MaxFrame = 8 << 20
const ( // service → part
    TStatus = "status"; TActivity = "activity"; TAskAllow = "ask_allow"; TAskScreen = "ask_screen"
    TCapture = "capture"; TSummary = "summary"; TOff = "off"
    // part → service
    TPartHello = "part_hello"; TEndSession = "end_session"; TTurnOff = "turn_off"; TScreenToggle = "screen_toggle"; TIdle = "idle"
    // replies
    TAnswer = "answer"; TImage = "image"; TAck = "ack"; TError = "error" )
type PartHello struct { Kind string `json:"kind"` }               // "part" | "turn_off"
type Status struct { Supporter string `json:"supporter"`; Connected bool `json:"connected"`; Mode proto.Mode `json:"mode,omitempty"`; ScreenOn bool `json:"screen_on"`; Lang string `json:"lang"` }
type Activity struct { Line string `json:"line"` }                // already localized, with "15:04  " prefix
type AskAllow struct { Supporter string; Mode proto.Mode }; type AskScreen struct { Supporter, Note string }
type Answer struct { Yes bool `json:"yes"` }; type EndSession struct { TurnOff bool `json:"turn_off"` }
type ScreenToggle struct { On bool `json:"on"` }; type Idle struct { Sec int64 `json:"sec"` }
type Summary struct { ID string `json:"id"`; Start, End time.Time; Supporter string; Lines []string }
type Conn struct{ … }  // IDs, waiters, one reader, like supporter.Session
func NewConn(c transport.MsgConn, handle func(ctx context.Context, env proto.Envelope) (typ string, body any)) *Conn // handle answers requests; "" typ = no reply
func (c *Conn) Run(ctx context.Context) error
func (c *Conn) Request(ctx context.Context, typ string, body any) (proto.Envelope, error)
func (c *Conn) Notify(typ string, body any) error
func (c *Conn) Close() error

package service
var ErrNotPaired = errors.New("service: permanent access is not set up")
type Relay interface { Connect(ctx context.Context) (Incoming, error); Session(ctx context.Context, token string) (transport.MsgConn, error); Forget(ctx context.Context) error }
type Incoming interface { Next(ctx context.Context) (string, error); Close() error }
func NewRelay(st device.State) Relay                     // relay.DialDevice / DialDeviceSession / ForgetDevice
type Sessions interface {
    Interactive() []uint32                                // sessions with a logged-on user
    Console() (id uint32, ok bool)                        // active console session with a user
    User(id uint32) (proto.ConsoleUser, error); Locked(id uint32) bool
}
type Launcher interface { Launch(sessionID uint32) (Proc, error) }; type Proc interface { Wait() error; Kill() error }
type EventKind int; const ( Logon EventKind = iota; Logoff; Lock; Unlock )
type Deps struct {
    Store device.Store; Lock device.Lock; Summaries device.JSONStore // "summaries.json" {"v":1,"pending":[link.Summary…]}
    NewRelay func(device.State) Relay; Sessions Sessions; Launcher Launcher
    Exec helper.Executor; Classify helper.Classifier; SystemInfo func(context.Context) (json.RawMessage, error)
    Info func(lang string) proto.Hello                    // computer, OS, User "NT AUTHORITY\SYSTEM"
    Log func(line string); Remove func() error            // Remove: turn-off shortcut + delete service
    Now func() time.Time; After func(time.Duration) <-chan time.Time
}
func New(d Deps) *Service
func (s *Service) Run(ctx context.Context) error          // ErrNotPaired at start if Store says ErrNoState; nil after turn-off
func (s *Service) SessionEvent(kind EventKind, sessionID uint32)
func (s *Service) ServePart(ctx context.Context, sessionID uint32, c transport.MsgConn) // one verified pipe client
func (s *Service) TurnOff(ctx context.Context) error
```
Behaviour pinned (the rest follows the spec):
- Device loop: backoff 1 s → 60 s; `relay.ErrUnknownDevice` → 10 min; a store error other than `ErrNoState` → retry in 1 min (never self-removal).
- Incoming: `Relay.Session` → `PinnedHandshake(RoleHelper, id, key, pairing.SupporterKey)` (failure: close, log nothing to the client) → `Lock.TryLock`; busy → read `start`, reply `error{ErrPCBusy}`, close → else `helper.Serve(ctx, ch, pairing.SupporterName, deps)` with a session UI: `AskAllow` true unless `Now − LastClientEnd < 60 min` and someone is logged in (then: unlocked console part connected → `ask_allow` with 120 s timeout, else false); `Activity` → localized line to every part + summary buffer; `ScreenViewOn` = per-session flag, starts at `pairing.ScreenAway`, set by `screen_toggle`; `AskScreenView` → `ask_screen` to the console part; `Capture` → `capture` to the console part (30 s), no part → error "the session part is not running"; `Presence` from Sessions; hello `Permanent`, `ConsoleUser`, `Locked`, `IdleSec` (last report + elapsed, -1 without part), `ScreenAway`. `end_session` from a part cancels Serve with `EndReason(ReasonEndedAtPC)` and saves `LastClientEnd`; with `TurnOff` it then turns off.
- Parts: launch in every `Interactive()` session at start and on `Logon`; relaunch on exit 2 s doubling to 5 min, reset after 10 min up; stop relaunching on `Logoff`; a `turn_off` hello connection may only send `turn_off`. On connect each part gets `status`, and the oldest pending summary if its session is the unlocked console.
- Summary rule: Decision 10, measured with `Now` on every change (part connect/disconnect, lock/unlock, logon/logoff).
- `TurnOff`: Decision 13 order; `turn_off` is acked after `Store.Delete`.

i18n (en / de): `act_permanent_off` "Permanent access turned off" / "Dauerhafter Zugang ausgeschaltet".

- [ ] **Step 1: Tests:** transport `TestStreamRoundTrip` (`net.Pipe`), `TestStreamTooLarge`; link `TestConnRequestReply`, `TestConnNotify`, `TestConnClosedWaiters`; service (fake Relay over `transport.Pipe`, the supporter side runs `PinnedHandshake` + raw proto messages; fake Sessions/Launcher/Lock; parts are `link.Conn`s with scripted answers): `TestServiceSessionNobodyLoggedIn` (no Allow asked; hello `Permanent`, no ConsoleUser, `IdleSec -1`; run executes; screenshot → `ErrNobodyLoggedIn`; ask_screen_view → `ErrNobodyAtPC`; summary stored), `TestServiceSessionUserPresent` (ConsoleUser, IdleSec from `idle`; part gets `status{connected}` and activity lines; ScreenAway true → screenshot via `capture`; false → `ErrScreenViewOff`; part `screen_toggle on` → works), `TestServiceLockedScreen`, `TestServiceRefusesWhenLocked` (ErrPCBusy, Exec never called), `TestServiceWrongSupporterKey` (nothing runs, lock not taken), `TestEndAtPCThenAllow` (end reason "ended at the PC"; reconnect at +10 min → `ask_allow`, No → denied, Yes → hello; at +61 min → not asked), `TestAllowAfterEndLockedDenies`, `TestAllowAfterEndNobodyLoggedIn`, `TestSummaryRule` (table: present all → none; locked 30 % → summary; part gone at end → summary; nobody → summary), `TestPartGoneMidSessionSummary`, `TestSummaryShownAndAcked` (next unlocked console part gets it; ack removes; locked part doesn't), `TestSummaryCap` (21st drops the oldest; 250 lines → 200), `TestTurnOffFromPart` (ack after Delete; Forget, `off` to parts, Remove; Run returns nil; log line), `TestTurnOffDuringSession` (supporter gets `end{permanent access turned off}`), `TestTurnOffRelayDown`, `TestTurnOffHelloOnly` (a `turn_off` connection sending `screen_toggle` is closed), `TestPartsLaunchedAndRestarted`, `TestDeviceLoopBackoff`, `TestNoStateStops`.
- [ ] **Step 2–4:** run `go test ./internal/transport ./internal/link ./internal/service` → FAIL; implement; run `go test ./... && go vet ./...` and the linux vet → PASS. **Step 5: Commit** `feat(service,link): service core, permanent sessions, session-part link, summaries, turn-off`

### Task 9: Windows service shell, WTS, launching the session part, named pipe

**Files:**
- Create: `internal/service/svc_windows.go`, `wts_windows.go`, `launch_windows.go`, `pipe_windows.go`, `scm_windows.go` (+ `svc_windows_test.go`, `wts_windows_test.go`, `pipe_windows_test.go`)
- Modify: `cmd/helper/main.go` (role `service`)

**Interfaces — Consumes:** Task 8, Task 7 (`ExePath`, `ServiceName`). **Produces:**
```go
func RunService(d Deps) error                  // svc.Run(install.ServiceName, &handler{…})
type handler struct{ … }                       // svc.Handler; accepts Stop|Shutdown|SessionChange
func (h *handler) Execute(args []string, r <-chan svc.ChangeRequest, s chan<- svc.Status) (bool, uint32)
func WTSSessions() Sessions                     // WTSEnumerateSessions, WTSGetActiveConsoleSessionId, WTSQueryUserToken + GetTokenUser/LookupAccount,
                                                // ProfileList\<SID>\ProfileImagePath, WTSQuerySessionInformationW(WTSSessionInfoEx) lock flag
func UserLauncher(exe string) Launcher          // WTSQueryUserToken → DuplicateTokenEx → CreateEnvironmentBlock → CreateProcessAsUser("\"exe\" agent", desktop "winsta0\default", CREATE_UNICODE_ENVIRONMENT)
func PipeName(sessionID uint32) string          // `\\.\pipe\RemoteHelp.<id>`
func PipeSDDL(userSID string) string            // "D:P(A;;GA;;;SY)(A;;0x12019b;;;<sid>)" — read/write without FILE_CREATE_PIPE_INSTANCE
type ClientCheck struct { Session uint32; Image string }
func ServePipes(ctx context.Context, sessionID uint32, userSID string, check ClientCheck, serve func(transport.MsgConn)) error // always one listening instance; FIRST_PIPE_INSTANCE on the first, retry every 30 s if taken
func checkClient(h windows.Handle, c ClientCheck) error // GetNamedPipeClientProcessId → ProcessIdToSessionId == c.Session, QueryFullProcessImageName equal (case-insensitive, cleaned) to c.Image
func DialPipe(ctx context.Context, sessionID uint32, serverPID func() (uint32, error)) (transport.MsgConn, error) // GetNamedPipeServerProcessId must equal serverPID()
func ServicePID() (uint32, error)               // OpenSCManager(connect) → OpenService(QUERY_STATUS) → QueryServiceStatusEx
```
Session-change mapping: `WTS_SESSION_LOGON 5 → Logon`, `LOGOFF 6 → Logoff`, `LOCK 7 → Lock`, `UNLOCK 8 → Unlock` (session ID from `*WTSSESSION_NOTIFICATION` in `EventData`). The handler starts `ServePipes` per interactive session (on Logon too) with `ClientCheck{session, install.ExePath(install.Windows())}` and `serve = s.ServePart`. `Run` returning `ErrNotPaired` → `Remove()` then report stopped; nil (TurnOff already called `Remove`) → report stopped. `cmd/helper service` builds `Deps` from `device.NewFileStore()`, `device.NewFileLock(device.DataDir(), "")`, `WTSSessions()`, `UserLauncher(ExePath)`, `helper.NewPowerShellExecutor`, `helper.NewPowerShellClassifier()`, `helper.NewSystemInfo`, `helper.HostInfo` (User replaced by `NT AUTHORITY\SYSTEM`), `Log` = `helper.NewActivityLog(device.DataDir(), state.Lang).Add`, `Remove` = remove the turn-off shortcut + mark the service for deletion (`mgr` `Delete`). Pipes: `CreateNamedPipe` with `FILE_FLAG_OVERLAPPED`, byte mode, wrapped with `os.NewFile` (runtime poller), framed by `transport.FromStream(…, link.MaxFrame)`.

- [ ] **Step 1: Tests (no admin):** `TestHandlerSessionChange` (call `Execute` with fake channels: SessionChange 5 for session 3 → `SessionEvent(Logon,3)`; Stop → StopPending then return), `TestHandlerNotPairedRemoves` (Run returns `ErrNotPaired` → Remove called once; Run returns nil → Remove not called again; Execute returns), `TestPipeServeAndVerify` (own user SID, `ClientCheck{own session, os.Executable()}`; a client in this process exchanges a frame), `TestPipeRejectsOtherImage` (Image `C:\other.exe` → closed before any frame), `TestPipeDACL` (`GetSecurityInfo` on the pipe: protected, SY `GENERIC_ALL`, user `0x12019b`, nothing else), `TestDialPipeChecksServer` (serverPID returning another PID → error, nothing sent), `TestConsoleSession` (`Console()` equals our session or skip on a server without console user), `TestUserInfoOwnToken` (helper for an explicit token: SID = current user, profile = `os.UserHomeDir()`), `TestLauncherNeedsSystem` (error without SYSTEM).
- [ ] **Step 2–4:** run `go test ./internal/service` → FAIL; implement; run `go test ./... && go vet ./...` → PASS. **Step 5: Commit** `feat(service): Windows service, WTS sessions, session-part launch, verified named pipes`

### Task 10: Session part (`agent` role): tray, banner, prompts, summary, turn-off

**Files:**
- Modify: `internal/winui/tray_windows.go`, `winui_windows.go` (+ tests) — tray menu and icon kinds
- Create: `internal/agent/agent.go` (portable), `agent_test.go`, `ui_windows.go`, `ui_windows_test.go`, `idle_windows.go`
- Modify: `cmd/helper/main.go` (role `agent [--turn-off]`), `internal/i18n/i18n.go`

**Interfaces — Consumes:** Task 8 link, Task 9 `DialPipe`/`ServicePID`, M2 `screen.Shot`. **Produces:**
```go
package winui
type MenuItem struct { Text string; OnClick func(); Disabled, Checked bool }
type TrayIcon int; const ( TrayIdle TrayIcon = iota /* IDI_APPLICATION */; TrayConnected /* IDI_INFORMATION */ )
func (w *Window) SetTrayMenu(items []MenuItem)   // right- and left-click open it (TrackPopupMenu); WM_COMMAND runs OnClick on the UI thread
func (w *Window) SetTrayIcon(k TrayIcon)
package agent
type Actions interface { EndSession(turnOff bool); TurnOff(); ScreenView(on bool) }
type UI interface {
    SetStatus(st link.Status); AddActivity(line string)
    AskAllow(ctx context.Context, supporter string, mode proto.Mode) bool
    AskScreen(ctx context.Context, supporter, note string) bool
    ShowSummary(ctx context.Context, s link.Summary) (turnOff bool)
    Off()                                          // permanent access is off: close everything
}
func Run(ctx context.Context, c transport.MsgConn, ui UI, capture func(context.Context) (proto.Image, error), idle func() time.Duration) error // part_hello{part}; idle every 30 s
func TurnOff(ctx context.Context, c transport.MsgConn) (supporter string, err error) // part_hello{turn_off}, waits for status, turn_off, ack
func NewPartUI(lang string, a Actions) (*PartUI, error) // windows; Loop on a locked thread
```
`PartUI` (winui): hidden owner window with the tray (tooltip `tray_permanent`, icon `TrayIdle`; while connected `tray_connected` and `TrayConnected`), tray menu "Show activity", "Allow screen view" (checked state; connected only), "Turn off permanent access", "End session" (connected only). Banner: TopMost, no close box, 600×44 DIPs at the top centre of the primary work area, shown only while connected: green label "● %s is connected – %s" (mode text), check box "Allow screen view", button "End session". Activity window 460×420 (list, last 500 lines), opened from the menu and for prompts; prompts are M2-style panels (Allow/Deny, neither default, Allow disabled 1 s, `Flash`). End asks in a small window: `end_confirm` with buttons "End session", "End and turn off permanent access", "Cancel" (Cancel default). Summary window 460×400: `summary_head` + lines + "OK" (default) and "Turn off permanent access". Turn-off from the menu asks `turn_off_q` (Yes/No, No default) first. `agent --turn-off`: `DialPipe` for `ProcessIdToSessionId(self)`; no service → message box `turn_off_none`; confirm `turn_off_q`; `TurnOff`; `turn_off_done`; pipe failure with a service present → `turn_off_failed`.

i18n (en / de): `tray_permanent` "RemoteHelp: %s can connect to this PC." / "RemoteHelp: %s kann sich mit diesem PC verbinden."; `tray_connected_perm` "RemoteHelp: %s is connected" / "RemoteHelp: %s ist verbunden"; `menu_activity` "Show activity" / "Aktivität anzeigen"; `menu_turn_off` "Turn off permanent access" / "Dauerhaften Zugang ausschalten"; `menu_end` "End session" / "Sitzung beenden"; `banner_permanent` "● %s is connected – %s" / "● %s ist verbunden – %s"; `end_confirm` "End the session with %s?" / "Sitzung mit %s beenden?"; `btn_end_turn_off` "End and turn off permanent access" / "Beenden und dauerhaften Zugang ausschalten"; `btn_cancel` "Cancel" / "Abbrechen"; `btn_ok` "OK" / "OK"; `summary_title` "While you were away" / "Während Sie nicht da waren"; `summary_head` "%s was connected to this PC from %s to %s. This was done:" / "%s war von %s bis %s mit diesem PC verbunden. Das wurde gemacht:"; `turn_off_q` "Turn off permanent access for %s? %s will no longer be able to connect to this PC without you." / "Dauerhaften Zugang für %s ausschalten? %s kann sich dann nicht mehr ohne Sie mit diesem PC verbinden."; `turn_off_done` "Permanent access is off." / "Der dauerhafte Zugang ist ausgeschaltet."; `turn_off_none` "Permanent access is not on." / "Der dauerhafte Zugang ist nicht eingeschaltet."; `turn_off_failed` "RemoteHelp is not responding. Try again in a minute." / "RemoteHelp antwortet nicht. Versuchen Sie es in einer Minute noch einmal."

- [ ] **Step 1: Tests:** agent (fake UI, service side a `link.Conn` over `transport.Pipe`): `TestAgentStatusAndActivity`, `TestAgentCapture` (`capture` → `image`; capture error → `error`), `TestAgentAskAllowAnswer`, `TestAgentSummaryTurnOff` (summary → UI says turnOff → `ack` then `turn_off`), `TestAgentIdleReports` (fake clock), `TestAgentOff` (`off` → `UI.Off`, Run returns nil), `TestTurnOffCommand`; winui `TestTrayMenuItems` (hidden window; posting the item's command runs OnClick; disabled item doesn't); PartUI (hidden windows): `TestPartBannerShownWhileConnected`, `TestPartEndConfirm` (each button → right Actions call; Cancel none), `TestPartAskAllow`, `TestPartSummaryOK`, `TestPartGerman` (tooltip and banner German).
- [ ] **Step 2–4:** run `go test ./internal/winui ./internal/agent` → FAIL; implement; run `go test ./... && go vet ./...` → PASS. **Step 5: Commit** `feat(agent): session part with tray, banner, prompts, summary and turn-off`

### Task 11: Setup dialog and one-time helper wiring

**Files:**
- Modify: `internal/helper/window_windows.go` (+ test), `internal/helper/client.go` (lock wait), `cmd/helper/main.go`, `internal/i18n/i18n.go`
- Modify: `internal/helper/session.go` (Deps.Lock), `session_test.go`

**Interfaces — Consumes:** Task 4 `Deps.Pair`, Task 7 `install.Pair`/`Install`, Task 2 `device.Lock`. **Produces:**
```go
const PermanentAllowDelay = 2 * time.Second
func (u *WindowUI) AskPermanent(ctx context.Context, supporter, replaces string) (allow, screenAway bool) // install.PairDeps.Ask
func (u *WindowUI) SetInstall(f func() error) // shows the "Install RemoteHelp on this PC" link button under the code; nil hides it
// Deps.Lock (new, optional): called by the helper session after the handshake and before AskAllow;
// a non-nil error refuses the session with proto error "someone else is connected to this PC"
// and the UI status `busy_permanent`. release is called when the session ends (any reason).
Lock func() (release func(), err error)
```
Setup panel (in the prompt area, window flashed and brought to front): bold `perm_q`, `perm_body`, `perm_honest`, `perm_replaces` (if any), check box `perm_screen` (unticked), Allow / Deny (neither default, Allow disabled for 2 s). ctx end → (false, false). `cmd/helper` one-time flow (elevated): `Deps.Lock` = try `device.NewFileLock(device.DataDir(), "")` once (no waiting); when taken, `ui.Status("busy_permanent", name)` (name from `device.NewFileStore().Load()`, "" → "your supporter"/"Ihr Helfer") and return the error; the helper then offers a new code as after any refused session; `Deps.Pair` = `install.Pair` with `PairDeps{Sys: install.Windows(), Store: device.NewFileStore(), Self: os.Executable(), Ask: ui.AskPermanent, Forget: <the relay.ForgetDevice closure from Task 7>, …}`; `SetInstall` runs `install.Install` and shows `installed`. `--no-admin`: no lock, no Pair, no install link.

i18n (en / de) — exact client text:
- `perm_q` "Let %s connect to this PC later, even when you're not here?" / "Darf %s sich später mit diesem PC verbinden, auch wenn Sie nicht da sind?"
- `perm_body` "%s will be able to fix problems on this PC without you, also with changes made without asking first. You'll see an icon in the taskbar while this is on, and a summary of what was done. You can turn it off at any time." / "%s kann dann Probleme auf diesem PC ohne Sie beheben, auch mit Änderungen ohne vorherige Rückfrage. Solange das eingeschaltet ist, sehen Sie ein Symbol in der Taskleiste und eine Zusammenfassung dessen, was gemacht wurde. Sie können es jederzeit ausschalten."
- `perm_honest` "Screen view only governs screenshots: with administrator rights, %s can do anything on this PC. Only allow this for someone you trust." / "Die Bildschirmansicht regelt nur Bildschirmfotos: Mit Administratorrechten kann %s auf diesem PC alles tun. Erlauben Sie das nur jemandem, dem Sie vertrauen."
- `perm_screen` "Also allow screen view when I'm not there" / "Bildschirmansicht auch erlauben, wenn ich nicht da bin"
- `perm_replaces` "This replaces access for %s." / "Das ersetzt den Zugang für %s."
- `install_link` "Install RemoteHelp on this PC" / "RemoteHelp auf diesem PC installieren"
- `busy_permanent` "%s is connected right now. Try again with a new code when that session has ended." / "%s ist gerade verbunden. Versuchen Sie es mit einem neuen Code, wenn diese Sitzung beendet ist."

- [ ] **Step 1: Tests:** `TestWindowUIAskPermanent` (Allow ignored before 2 s; default unticked → (true,false); ticked → (true,true); Deny → (false,false); ctx cancel → (false,false), panel hidden), `TestWindowUIAskPermanentReplaces` (replaces line shown; absent when ""), `TestWindowUIAskPermanentGerman`, `TestWindowUIInstallLink` (click → f called once, `installed` shown; nil → hidden), `TestSessionLockRefusesBusy` (in `internal/helper` session tests: Lock returns error → supporter gets "someone else is connected to this PC", AskAllow never called, UI status `busy_permanent`; Lock ok → release called exactly once at session end, also when the helpee denies), `TestWindowUIBusyStatus`.
- [ ] **Step 2–4:** run → FAIL; implement; run `go test ./... && go vet ./...` → PASS; `.\scripts\build.ps1` → `bin\helper.exe` ≤ 12 MB.
- [ ] **Step 5: Commit** `feat(helper): permanent access setup dialog, install link, one session per PC`

### Task 12: End-to-end tests and docs

**Files:**
- Create: `internal/e2e/permanent_test.go`
- Modify: `README.md`, `docs/superpowers/2026-11-20-m1-followups.md`

- [ ] **Step 1: Tests** (real relay with `Options.Devices`, real supporter `Manager`, real `service.Service` with in-memory Store, real `device.NewFileLock` in a temp dir with the test SID, fake Sessions/Launcher/Remove, `install.Pair` with a fake System): `TestE2EPairAndReconnect` (one-time session → `RequestPermanent("Müller office")` → service started on the saved state → `Connect(ctx, "Müller office")` → run works, hello `Permanent`, ConsoleUser nil), `TestE2ERemoveDevice` (supporter removes → device's `Next` gets `ErrUnknownDevice`; connect → `ErrNoSuchDevice`), `TestE2ETurnOff` (service `TurnOff` → relay forgets; list shows it unregistered; connect fails), `TestE2ESwappedDeviceKey` (supporter's stored device key replaced → `secure.ErrPeerKey`; device's Exec never called), `TestE2EBusy` (lock held by the "one-time helper" → `ErrPCBusy`; released → connect works), `TestE2ERePairSameSupporter` (same device ID, relay upsert, still one device).
- [ ] **Step 2: Run** `go test ./... && go vet ./...` and the linux vet → PASS.
- [ ] **Step 3: Docs.** README: "Install RemoteHelp" (link in the window, `helper.exe install`/`uninstall`, Apps & features); "Permanent access" for supporters (agent asks, human confirms, client allows; `list_devices`, `connect("name")`, connect reply fields, HKEY_USERS hint; one session per PC; Allow after a client End within 60 min); `supporter devices`, `supporter key export/import` (move to another supporter PC; keep the export file safe); client instructions (de/en: tray icon, banner, End, summary, turning off from tray or Start menu without admin rights, uninstall); trust wording (5.9): screen view governs the screenshot tool only, a supporter with admin access is trusted with the PC, scripts in permanent sessions run as SYSTEM in session 0; manual smoke test: real install (UAC, Start menu, Apps & features entry), setup dialog (German and English), service running after restart with nobody logged in (connect, run, screenshot → "nobody is logged in"), locked screen ("the screen is locked"), logged in with banner and tray, End at the PC then reconnect within 60 min (Allow prompt; no answer = Deny), summary at next login, turn off from the Start menu as a standard user, uninstall (program folder gone, `activity.log` kept), `relay serve --devices`. Follow-ups: tick the classifier module path and the M3 items done; replace "scripts that cannot read the desktop" with the 5.9 ruling; add what this milestone deferred (review findings).
- [ ] **Step 4: Commit** `test(e2e),docs: M3a permanent access`. Do not push; the controller pushes after the final review.
