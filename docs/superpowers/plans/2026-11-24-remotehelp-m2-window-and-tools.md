# RemoteHelp M2 (helper window, screen view, file and system tools) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give the helpee a real window (code, Allow/Deny, connected banner, screen-view toggle, activity list, End button, tray icon) and give the agent `read_file`, `list_dir`, `write_file`, `screenshot`, `system_info` and `request_screen_view`, plus a scrollable approval dialog for the supporter.

**Architecture:** New request/reply message pairs in `internal/proto`; the helper's session loop dispatches every request type to one worker (still one request at a time). File tools are plain Go on the helper; screenshots use GDI in a new `internal/screen` package; `system_info` is an embedded read-only PowerShell script. A small raw-Win32 layer (`internal/winui`, no third-party UI library) draws the helper window and the supporter's approval dialog. `helper.exe` becomes a GUI-subsystem program; `--console` keeps the M1 console UI.

**Tech Stack:** Go 1.27.4, `golang.org/x/sys/windows` (user32/gdi32/shell32 via `NewLazySystemDLL`), stdlib `image`, `image/jpeg`, existing deps. No new modules.

**Spec:** `docs/superpowers/specs/2026-11-20-remote-support-design.md` (§7.2, §7.5, §8), M1 plan `docs/superpowers/plans/2026-11-20-remotehelp-m1-core-session.md`, follow-ups `docs/superpowers/2026-11-20-m1-followups.md`.

## Global Constraints

- Everything the helpee sees is German and English (`internal/i18n`, picked from the Windows display language, fallback English). Supporter tool and agent-facing descriptions: English only.
- Screen view is **off by default**; only the helpee switches it on (checkbox, or answering Allow to `request_screen_view`). `screenshot` fails with "screen view is off" otherwise, in both modes.
- The helpee can always see that someone is connected and can end it with one click; closing the window ends the session and exits.
- In Supervised mode every change needs the human's approval: `write_file` always asks; `read_file`, `list_dir`, `screenshot`, `system_info` don't.
- No new Go modules. No cgo. `helper.exe` stays ≤ 12 MB.
- Text from the supporter or agent shown to the helpee goes through `printable()` (no control characters) and is cut to 80 characters.
- Every message must fit the channel: `secure.MaxPlaintext` (4 MiB); replies are built to stay under `maxReply`.
- Tests: `go test ./...` and `go vet ./...` pass on Windows; commit after each task on `main` with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Decisions made for M2 (owner asleep; recorded for review)

1. Raw Win32 via `x/sys/windows` instead of walk/webview: smallest binary, no new modules. Cost if wrong: rewrite of two windows.
2. Helpee prompts (Allow, screen view) are in-window panels with Allow/Deny buttons, **neither is the default button**, so a stray Enter answers nothing; the window flashes and comes to the front.
3. Allow prompt becomes cancellable (`AskAllow(ctx, …)`): a supporter who gives up or ends during the prompt closes it.
4. File tools reject relative paths, UNC and device paths (`\\…`), alternate data streams (`:` after the drive) and reserved device names; use `run_powershell` (with approval) for those. Read ≤ 1 MiB per call (offset for more), write ≤ 2 MiB, list ≤ 2000 entries.
5. `write_file` is atomic (temp file in the same folder, then rename); the parent folder must exist.
6. Screenshot: whole virtual desktop (all monitors), scaled so the longer side ≤ 1568 px, JPEG (quality stepped down until it fits). Captured by the helper process, which in run-once mode runs in the helpee's desktop session.
7. Agents may pass `note` (plain words, in the helpee's language) with every tool; the helpee's activity list shows it instead of the first script line. `connect` tells the agent the language.
8. Approval for `write_file` is bound to `proto.WriteHash(path, data)` (same trust model as M1's script hash).
9. Supporter approval dialog: scrollable read-only text with the whole (escaped) script or file preview, Approve enabled after 2 s, Decline is the default and Esc/close declines. The 40-line cap goes; the escaping stays.
10. `--console` keeps the M1 console UI (no screen view there); `--no-admin` skips elevation for local testing.
11. Deferred to later: approval proof the agent can't drive, launching programs that outlive a script, app icon resource. (The supporter live feed with Stop was first deferred, then added as Task 8 at 01:15 because the build was ahead of schedule.)

## Review Focus

1. Helpee closes the window (or presses End) while the Allow or screen-view prompt is open or a command runs → the supporter gets `end` with reason "helper closed" within seconds, the process exits, nothing hangs. (Task 1 test `TestServeAllowCancelledBySupporterEnd`, Task 6 test `TestWindowUICloseDuringPrompt`.)
2. Screen view switched off between `request_screen_view` and `screenshot`, or capture impossible (locked screen / UAC desktop) → a clear error, never a stale or black image reported as success. (Task 3 `TestScreenshotOffAfterToggle`, `TestScreenshotCaptureError`.)
3. Unusual paths: relative, `\\server\share`, `\\?\C:\x`, `C:\a.txt:hidden`, `C:\x\CON`, a folder passed to `read_file`, a missing parent for `write_file` → clear errors, nothing written, no network access. (Task 2 `TestCheckPath`, `TestWriteFileMissingParent`.)
4. Big inputs: a 50 MB file read returns the first 1 MiB with `eof=false` and the real size; a 7680×2160 desktop is scaled to ≤ 1568 px and fits in one message; a 2000+ entry folder is truncated with `truncated=true`. (Task 2 `TestReadFileChunks`, `TestListDirTruncates`; Task 3 `TestScaleFitsMaxSide`, `TestEncodeJPEGFits`.)
5. Supporter-controlled text (supporter name, note) with control/bidi characters or 10 000 characters can't spoof or overflow the helpee's window. (Task 1 `TestNoteSanitised`.)

---

### Task 1: Protocol messages, note, generic dispatch, cancellable Allow

**Files:**
- Modify: `internal/proto/proto.go`, `internal/proto/proto_test.go`
- Modify: `internal/helper/session.go`, `internal/helper/session_test.go`
- Modify: `internal/helper/console_windows.go` (+ its test), `internal/i18n/i18n.go`
- Modify all `helper.UI` fakes: `internal/supporter/client_test.go`, `internal/supporter/mcpserver/server_test.go`, `internal/e2e/e2e_test.go`

**Interfaces — Produces:**
```go
// proto
const (
    TReadFile = "read_file"; TFileData = "file_data"
    TListDir = "list_dir";   TDirList = "dir_list"
    TWriteFile = "write_file"; TWritten = "written"
    TScreenshot = "screenshot"; TImage = "image"
    TSystemInfo = "system_info"; TSysInfo = "sys_info"
    TAskScreenView = "ask_screen_view"; TScreenView = "screen_view"
)
type Run struct { Script string; TimeoutSec int; ApprovedSHA256 string; Note string `json:"note,omitempty"` }
type ReadFile struct { Path string `json:"path"`; Offset int64 `json:"offset,omitempty"`; MaxBytes int `json:"max_bytes,omitempty"`; Note string `json:"note,omitempty"` }
type FileData struct { Path string `json:"path"`; Size int64 `json:"size"`; Offset int64 `json:"offset"`; Data []byte `json:"data"`; EOF bool `json:"eof"` }
type ListDir struct { Path, Note string }
type DirEntry struct { Name string `json:"name"`; Dir bool `json:"dir"`; Size int64 `json:"size"`; Modified time.Time `json:"modified"` }
type DirList struct { Path string `json:"path"`; Entries []DirEntry `json:"entries"`; Truncated bool `json:"truncated,omitempty"` }
type WriteFile struct { Path string `json:"path"`; Data []byte `json:"data"`; ApprovedSHA256 string `json:"approved_sha256,omitempty"`; Note string `json:"note,omitempty"` }
type Written struct { Path string `json:"path"`; Bytes int64 `json:"bytes"` }
type Screenshot struct { Note string `json:"note,omitempty"` }
type Image struct { MIME string `json:"mime"`; Data []byte `json:"data"`; Width int `json:"width"`; Height int `json:"height"` }
type SystemInfo struct { Note string `json:"note,omitempty"` }
type SysInfo struct { Info json.RawMessage `json:"info"` }
type AskScreenView struct { Note string `json:"note,omitempty"` }
type ScreenView struct { On bool `json:"on"` }
func WriteHash(path string, data []byte) string // hex SHA-256 of "write_file\x00"+path+"\x00"+hex(SHA-256(data))
const ErrScreenViewOff = "screen view is off" // proto.Error.Message the helper sends

// helper
type UI interface {
    AskAllow(ctx context.Context, supporter string, mode proto.Mode) bool // false when ctx ends
    Activity(kind ActivityKind, detail string)
    Ended(reason string)
    ScreenViewOn() bool                                         // safe from any goroutine
    AskScreenView(ctx context.Context, supporter string) bool   // turns screen view on if allowed
}
// new ActivityKinds after ActEnded: ActReadFile, ActListDir, ActWroteFile, ActScreenshot, ActSystemInfo, ActScreenViewAsked
type Deps struct { …existing…; Capture func(ctx context.Context) (proto.Image, error); SystemInfo func(ctx context.Context) (json.RawMessage, error) }
func noteOr(note, fallback string) string // printable(note) cut to 80 runes, or fallback if empty after that
```
`printable` moves from `console_windows.go` to a non-build-tagged file (`internal/helper/text.go`) so both UIs and the session use it.

- [ ] **Step 1: Tests (proto):** `TestWriteHash` (stable known value for `WriteHash("C:\\a.txt", []byte("hi"))`, differs when path or data change, differs from `ScriptHash`); round-trip encode/decode of `FileData` with binary data (base64 in JSON).
- [ ] **Step 2: Tests (session):**
  - `TestServeAllowCancelledBySupporterEnd`: fake UI whose `AskAllow` blocks until ctx ends; supporter sends `start` then `end`; `AskAllow` returns false (ctx cancelled), Serve returns without sending `denied`, `Ended` not required.
  - `TestServeAllowCancelledByClose`: Serve's ctx cancelled during `AskAllow` → helper sends `end{reason:"helper closed"}`.
  - `TestRunNoteShownInActivity`: run with `note:"Checking sound devices"` → activity detail is the note; without note → first script line.
  - `TestNoteSanitised`: note `"a\x1b[2Jb\u202e" + strings.Repeat("x", 10000)` → detail has no control or bidi-override characters (`U+202A–U+202E`, `U+2066–U+2069` are dropped too) and ≤ 80 runes.
  - `TestUnknownTypeStillErrors` stays green; `TestDispatchBusy`: a second request of any new type while one runs gets `error{"busy"}`.
- [ ] **Step 3: Run** `go test ./internal/proto ./internal/helper` → new tests FAIL.
- [ ] **Step 4: Implement.** In `loop`, every request type (`run` and the six new ones) is decoded and handed to one worker goroutine via `s.handle(workCtx, mode, env) outcome`; `handleRun` becomes one handler. Handlers for the new types are stubs returning `error{"not supported"}` in this task (Tasks 2–4 fill them). `Serve` runs `AskAllow` on a goroutine with a cancellable ctx and keeps reading: `end` or a channel error cancels the ask and returns (nil / error); Serve's ctx ending cancels the ask and sends `end{helper closed}`. Extend `printable` to drop bidi controls. ConsoleUI: `AskAllow` reads on a goroutine and returns false when ctx ends; `ScreenViewOn` false; `AskScreenView` returns false. Update all UI fakes. Add i18n keys used later: `act_read_file` "Read file: %s"/"Datei gelesen: %s", `act_list_dir` "Looked at folder: %s"/"Ordner angesehen: %s", `act_wrote_file` "Changed file: %s"/"Datei geändert: %s", `act_screenshot` "Took a screenshot"/"Bildschirmfoto aufgenommen", `act_system_info` "Read system information"/"Systeminformationen gelesen", `act_screen_asked` "Asked to see your screen"/"Bitte um Bildschirmansicht".
- [ ] **Step 5: Run** `go test ./... && go vet ./...` → PASS.
- [ ] **Step 6: Commit** `feat(proto,helper): M2 messages, notes, generic dispatch, cancellable Allow`

### Task 2: File tools on the helper

**Files:**
- Create: `internal/helper/files.go`, `internal/helper/files_test.go` (path checks are Windows rules; tag `_windows` if needed)
- Modify: `internal/helper/session.go` (wire handlers)

**Interfaces — Consumes:** Task 1 types. **Produces:**
```go
const MaxReadBytes = 1 << 20; MaxWriteBytes = 2 << 20; MaxDirEntries = 2000
func checkPath(p string) (string, error) // cleaned absolute local path or an error whose text the agent sees
func readFile(r proto.ReadFile) (proto.FileData, error)
func listDir(l proto.ListDir) (proto.DirList, error)
func writeFile(w proto.WriteFile) (proto.Written, error)
```
- [ ] **Step 1: Tests:**
  - `TestCheckPath`: accepts `C:\Windows`, `c:/temp/../temp/a.txt` (→ `c:\temp\a.txt`); rejects `a.txt`, `\Windows`, `C:a.txt`, `\\server\share\a`, `\\?\C:\a`, `\\.\PhysicalDrive0`, `C:\a.txt:hidden`, `C:\x\CON`, `C:\x\nul.txt`, `C:\x\COM1`, `""`.
  - `TestReadFileChunks`: 3 MiB temp file; read with no MaxBytes → 1 MiB, `Size`=3 MiB, `EOF=false`; read at offset 2.5 MiB → 0.5 MiB, `EOF=true`; MaxBytes 10 → 10 bytes; MaxBytes 5 MiB → capped to 1 MiB; offset past end → empty, `EOF=true`; a directory → error "is a folder".
  - `TestListDirTruncates`: folder with 2005 files → 2000 entries, `Truncated`; entries sorted folders first then by name (case-insensitive); a file path → error "not a folder".
  - `TestWriteFileAtomic`: writes, overwrites, leaves no temp file; data > 2 MiB → error, file unchanged.
  - `TestWriteFileMissingParent`: parent missing → error, nothing created.
  - Session: `TestWriteFileSupervisedNeedsApproval` (no hash → `approval_required{reason:"writes a file"}` and nothing written; with `ApprovedSHA256 == WriteHash(path,data)` → written; hash for other data → approval again); `TestWriteFileAutoMode` writes directly; `TestReadFileActivity` (activity `ActReadFile` with the path or note).
- [ ] **Step 2: Run** → FAIL. **Step 3: Implement** (errors in plain English, e.g. "path must be a full local path such as C:\\folder\\file.txt"; temp file `.<name>.rh-<random>.tmp`, `Sync`, `os.Rename`, remove temp on failure). Replies use `s.reply`, so a too-large reply still becomes "result too large".
- [ ] **Step 4: Run** `go test ./internal/helper` → PASS; **Step 5: Commit** `feat(helper): read_file, list_dir, write_file`

### Task 3: Screenshots and screen view request

**Files:**
- Create: `internal/screen/scale.go`, `internal/screen/scale_test.go` (portable), `internal/screen/capture_windows.go`, `internal/screen/capture_windows_test.go`
- Modify: `internal/helper/session.go` (+ test)

**Interfaces — Produces:**
```go
package screen
const MaxSide = 1568
func Scale(src image.Image, maxSide int) *image.RGBA           // area-average; returns src size if it already fits
func EncodeJPEG(img image.Image, maxBytes int) ([]byte, error)  // quality 80, 65, 50, 35, then error
func Capture() (*image.RGBA, error)                            // whole virtual desktop via GetDC(0)+BitBlt(SRCCOPY|CAPTUREBLT) into a 32-bit DIB
func Shot(maxBytes int) (proto.Image, error)                    // Capture → Scale(MaxSide) → EncodeJPEG; MIME "image/jpeg"
```
- [ ] **Step 1: Tests:** `TestScaleFitsMaxSide` (7680×2160 → 1568×441, a 100×50 image unchanged, colours of a two-colour image average correctly at the seam); `TestEncodeJPEGFits` (noisy 1568×1568 image with maxBytes 200 000 → ≤ 200 000 bytes, decodes; maxBytes 100 → error); `TestCaptureWindows` (skips with `t.Skip` if `GetDC(0)` fails, e.g. no desktop; else width/height > 0). Session: `TestScreenshotOff` (UI `ScreenViewOn()==false` → `error{"screen view is off"}`, Capture not called); `TestScreenshotOffAfterToggle` (on at request, off by the time capture returns → error, image dropped); `TestScreenshotCaptureError` (Capture error → `error{"screen could not be captured: …"}`); `TestAskScreenView` (UI answers true → `screen_view{on:true}`; activity `ActScreenViewAsked`); already on → `on:true` without asking.
- [ ] **Step 2: Run** → FAIL. **Step 3: Implement.** The helper's session checks `ScreenViewOn()` before and after `Deps.Capture`. `cmd/helper` wires `Deps.Capture` to `screen.Shot(maxReply-64KiB)` (Task 6 does the wiring; here use it in tests via fakes only). Call `SetProcessDpiAwarenessContext(-4)` lives in `winui.InitDPI` (Task 6); `Capture` itself uses `GetSystemMetrics(SM_XVIRTUALSCREEN…)`.
- [ ] **Step 4: Run** → PASS; **Step 5: Commit** `feat(screen,helper): screenshot and request_screen_view`

### Task 4: system_info

**Files:**
- Create: `internal/helper/sysinfo.ps1` (embedded), `internal/helper/sysinfo.go`, `internal/helper/sysinfo_windows_test.go`
- Modify: `internal/helper/session.go` (+ test)

**Interfaces — Produces:** `func NewSystemInfo(e Executor) func(ctx context.Context) (json.RawMessage, error)` — runs the embedded script (60 s timeout) without the classifier; output must be one JSON object (validated with `json.Valid` and starting `{`), else error with the first 500 characters of stderr.

The script prints `ConvertTo-Json -Depth 5 -Compress` of an object with keys (all from CIM/registry, never parsed text, each section in its own `try` so one failure gives `null` plus an `errors` array entry): `os` (caption, version, build, display_version from `HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion`, install_date, last_boot, uptime_hours, locale, architecture), `computer` (manufacturer, model, bios_version, serial), `cpu` (name, cores, logical), `memory` (total_gb, free_gb), `disks` (fixed logical disks: drive, filesystem, size_gb, free_gb), `gpus` (name, driver_version), `network` (IP-enabled adapters: description, mac, ipv4, gateway, dns), `audio` (`Win32_SoundDevice` name+status, plus `Get-PnpDevice -Class AudioEndpoint` friendly name+status), `problem_devices` (`Win32_PnPEntity` with ConfigManagerErrorCode ≠ 0: name, class, error_code), `battery` (charge %, status) or null, `pending_reboot` (bool from the CBS/WindowsUpdate RebootRequired keys and PendingFileRenameOperations), `defender` (`Get-MpComputerStatus` AV enabled, signature age) or null.

- [ ] **Step 1: Tests:** `TestSystemInfoRealPowerShell` (Windows, real executor: valid JSON object with keys `os`, `memory`, `disks`; `os.build` non-empty; runs < 60 s); `TestSystemInfoBadOutput` (fake executor printing `oops` → error); session `TestSystemInfoNoClassifier` (classifier that fails the test if called; result `sys_info`; activity `ActSystemInfo`).
- [ ] **Step 2–4:** run → FAIL, implement, run → PASS. **Step 5: Commit** `feat(helper): system_info`

### Task 5: Supporter client and MCP tools

**Files:**
- Modify: `internal/supporter/client.go`, `internal/supporter/manager.go`, `internal/supporter/approve_windows.go`, `internal/supporter/approve_other.go`, `internal/supporter/client_test.go`
- Modify: `internal/supporter/mcpserver/server.go`, `server_test.go`, `errors_test.go`
- Modify: `cmd/supporter/repl.go` (+ test) for the `Run` signature

**Interfaces — Consumes:** Task 1 types. **Produces:**
```go
type Approval struct { SessionID, Computer, Action, Body, Reason, Note string } // Action: "run a PowerShell script" | "write a file"
type Approver interface { ChooseMode(ctx context.Context) (proto.Mode, error); Approve(ctx context.Context, a Approval) (bool, error) }
var ErrScreenViewOff = errors.New("screen view is off")
var ErrUnknownSession = errors.New("unknown session") // Manager.Get/End wrap it; replaces isUnknown's string prefix
func (s *Session) Run(ctx context.Context, script string, timeout time.Duration, note string) (proto.Result, error)
func (s *Session) ReadFile(ctx context.Context, path string, offset int64, maxBytes int, note string) (proto.FileData, error)
func (s *Session) ListDir(ctx context.Context, path, note string) (proto.DirList, error)
func (s *Session) WriteFile(ctx context.Context, path string, data []byte, note string) (proto.Written, error)
func (s *Session) Screenshot(ctx context.Context, note string) (proto.Image, error)
func (s *Session) SystemInfo(ctx context.Context, note string) (json.RawMessage, error)
func (s *Session) AskScreenView(ctx context.Context, note string) (bool, error)
func approvalText(a Approval) string // header: computer, session, action, reason, agent note; then the escaped body
```
All requests share the existing `request` (busy token, IDs, late-reply release) generalised to any type; approval-required replies go to the Approver and are retried with the hash (`ScriptHash` for run, `WriteHash` for write). Write approval body: `Path: …\nSize: N bytes\n\n` + the content if valid UTF-8 (else "(binary data, not shown)"). Audit lines gain `op` ("run", "read_file", "list_dir", "write_file", "screenshot", "system_info", "ask_screen_view"), `path`, `bytes`; reads are logged too.

MCP tools (descriptions tell the agent about `note`: "optional; a few plain words in the helpee's language (see connect's lang) shown in the helpee's activity list"):
- `run_powershell` + `note`.
- `read_file{session,path,offset?,max_bytes?,note?}` → text: content if UTF-8 (BOM stripped) or UTF-16 with BOM (decoded), else base64; structured `{path,size,offset,bytes,eof,encoding:"utf-8"|"utf-16"|"base64",content}`.
- `list_dir{session,path,note?}` → text table `D/F  size  modified  name`; structured `{path,entries,truncated}`.
- `write_file{session,path,content,encoding?:"utf-8"(default)|"base64",note?}` → "Wrote N bytes to path." In Supervised mode it waits for approval.
- `screenshot{session,note?}` → `mcp.ImageContent{MIMEType:"image/jpeg"}` + text "W×H screenshot"; "Screen view is off. Ask the helpee with request_screen_view." when off.
- `system_info{session,note?}` → text = the JSON; structured = the object.
- `request_screen_view{session,note?}` → `{screen_view:bool}`; text says whether the helpee allowed it.
- `connect` text adds: "Helpee language: de. Write notes in German." (or English).
- `end_session` maps errors through `sessionErr`.
- [ ] **Step 1: Tests:** client: `TestWriteFileApprovalFlow` (approver gets `Action:"write a file"`, body has path and content; approved → written), `TestWriteFileDeclined`, `TestScreenshotOffError` (`errors.Is(err, ErrScreenViewOff)`), `TestReadFileRoundTrip`, `TestAuditLogsOps`; MCP: `TestToolsListed` lists the 10 tools, `TestReadFileToolEncodings` (utf-8, utf-16 BOM, binary → base64), `TestScreenshotToolImage` (fake capture → ImageContent with jpeg MIME), `TestWriteFileToolBase64`, `TestEndSessionEnded` (ended session → "Session ended (…)."), `TestUnknownSession` still passes via `ErrUnknownSession`. Update all `Approve` fakes and `Run` callers.
- [ ] **Step 2–4:** run → FAIL, implement, run `go test ./... && go vet ./...` → PASS. **Step 5: Commit** `feat(supporter,mcp): file, screen and system tools`

### Task 6: Win32 layer and the helper window

**Files:**
- Create: `internal/winui/winui_windows.go` (+ `controls_windows.go`, `tray_windows.go` as needed), `internal/winui/winui_windows_test.go`
- Create: `internal/helper/window_windows.go`, `internal/helper/window_windows_test.go`
- Modify: `cmd/helper/main.go`, `scripts/build.ps1` (`-H windowsgui` in the helper's ldflags), `internal/i18n/i18n.go`

**Interfaces — Produces:**
```go
package winui
func InitDPI()                                       // SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2); errors ignored
type Options struct { Title string; Width, Height int /*DIPs*/; TopMost bool; OnClose func() /* called on the UI thread; window stays until Destroy */ }
func NewWindow(o Options) (*Window, error)           // caller's goroutine must have runtime.LockOSThread and later call Loop
func (w *Window) Loop()                              // returns after Destroy
func (w *Window) Post(f func())                      // from any goroutine; runs f on the UI thread; no-op after Destroy
func (w *Window) Destroy(); func (w *Window) SetTitle(s string); func (w *Window) Flash() // FlashWindowEx + SetForegroundWindow
func (w *Window) Label(x, y, w, h int, text string) *Control
func (w *Window) Button(x, y, w, h int, text string, onClick func()) *Control   // never BS_DEFPUSHBUTTON unless SetDefault
func (w *Window) CheckBox(x, y, w, h int, text string, onChange func(bool)) *Control
func (w *Window) ListBox(x, y, w, h int) *Control
func (w *Window) TextBox(x, y, w, h int, multiline, readOnly bool) *Control     // scrollbars when multiline
func (w *Window) AddTray(tooltip string) error; func (w *Window) SetTrayTip(s string); func (w *Window) RemoveTray()
func (c *Control) SetText(s string); Text() string; Show(bool); Enable(bool); SetChecked(bool); Checked() bool
func (c *Control) AddLine(s string)                  // ListBox: append, keep last 500, scroll to end
func (c *Control) SetFont(points int, bold bool); SetColors(fg, bg uint32 /*0x00BBGGRR*/); SetDefault()
func MessageBox(owner *Window, title, text string, flags uint32) int
```
Control methods are UI-thread only. Coordinates are DIPs scaled by `GetDpiForWindow`. Font: the system message font (`SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS)`).

```go
package helper
func NewWindowUI(lang string, noAdmin bool) (*WindowUI, error) // creates the window; call (*WindowUI).Loop on the locked main thread
// WindowUI implements UI plus: ShowCode(code string); WaitRetry(ctx) error; Status(key string, args ...any);
// Finished(err error) — shows the final state and turns End into Close; Done() <-chan struct{} — closed when the helpee closes the window or presses End;
```
Layout (DIPs, 460 wide): coloured banner (grey "Not connected" / green "● Connected: %s – %s"), code title + code (28 pt bold) + hint, prompt panel (wrapped question, **Allow** / **Deny** buttons, neither default), "Allow screen view" checkbox (disabled until connected, unchecked; unchecking turns it off at once), "Activity" list with `15:04  text` lines, bottom **End session** button (after the session: **Close**). Tray icon with tooltip "RemoteHelp – connected: %s" while connected; clicking it restores the window. Prompts call `Flash()`. Supervised/Auto wording from the existing `mode_*` keys.

New i18n keys (en / de): `banner_idle` "Not connected"/"Nicht verbunden"; `banner_connected` "Connected: %s – %s"/"Verbunden: %s – %s"; `allow_prompt` "%s wants to connect to this PC (%s). Allow?"/"%s möchte sich mit diesem PC verbinden (%s). Erlauben?"; `screen_prompt` "%s asks to see your screen. Allow?"/"%s möchte Ihren Bildschirm sehen. Erlauben?"; `btn_allow` "Allow"/"Erlauben"; `btn_deny` "Deny"/"Ablehnen"; `screen_toggle` "Allow screen view"/"Bildschirmansicht erlauben"; `activity` "Activity"/"Aktivität"; `btn_end` "End session"/"Sitzung beenden"; `btn_close` "Close"/"Schließen"; `retry_click` "Several connection attempts failed. Click \"New code\"."/"Mehrere Verbindungsversuche sind fehlgeschlagen. Klicken Sie auf „Neuer Code“."; `btn_new_code` "New code"/"Neuer Code"; `tray_tip` "RemoteHelp – connected: %s"/"RemoteHelp – verbunden: %s".

`cmd/helper/main.go`: `winui.InitDPI()`; flags `--console` (M1 console flow, after `AttachConsole(ATTACH_PARENT_PROCESS)` or `AllocConsole` and reopening `CONIN$`/`CONOUT$`), `--no-admin` (skip elevation). GUI flow: not elevated → `RelaunchElevated`; on cancel a localized `MessageBox` with `admin_needed`; no relay → `MessageBox(noRelay)`. Main goroutine `runtime.LockOSThread`, builds the WindowUI, starts `RunClient` on a goroutine with a ctx cancelled by `Done()`, wires `Deps.Capture` to `screen.Shot` and `Deps.SystemInfo` to `helper.NewSystemInfo(exec)`, then `Loop()`. Closing the window: cancel ctx, wait up to 5 s for `RunClient` to return (so `end` is sent), then `Destroy`.
- [ ] **Step 1: Tests** (Windows, real windows, created hidden/off-screen is fine): `TestWindowPostRunsOnUIThread`; `TestControlsText` (SetText/Text, AddLine keeps 500); `TestWindowUIAskAllow` (simulate Allow via the button's `onClick` posted → true; Deny → false); `TestWindowUICloseDuringPrompt` (ctx cancelled while `AskAllow` waits → returns false, prompt hidden); `TestWindowUIScreenToggle` (`ScreenViewOn` false initially; checkbox callback true → true; `AskScreenView` Allow sets the checkbox and returns true); `TestWindowUIActivityGerman` (lang de: activity line uses German text, banner German).
- [ ] **Step 2–4:** run → FAIL, implement, run `go test ./... && go vet ./...` → PASS; `.\scripts\build.ps1` builds; `bin\helper.exe` ≤ 12 MB.
- [ ] **Step 5: Manual check:** `bin\helper.exe --no-admin --relay ws://127.0.0.1:<port>` against a local `relay serve`: window shows a code; `supporter shell <code>` → Allow panel appears; End session ends the shell. Close windows afterwards.
- [ ] **Step 6: Commit** `feat(helper): helper window with banner, prompts, screen toggle, activity, tray`

### Task 7: Supporter approval dialog

**Files:**
- Create: `internal/supporter/approvaldlg_windows.go` (+ test)
- Modify: `internal/supporter/approve_windows.go`, `internal/supporter/client.go` (drop the 40×100 caps for the dialog; keep `visible()` escaping and a 256 KiB body cap with a warning), `client_test.go`

**Interfaces — Consumes:** `winui` (Task 6), `Approval` (Task 5). **Produces:** `func showApproval(ctx context.Context, a Approval, delay time.Duration) (bool, error)` — own locked thread; TopMost window 640×520 DIPs titled "RemoteHelp – approve change?"; header label = `approvalText` header; read-only multiline TextBox with the escaped body; **Decline** (default, Esc and close also decline) and **Approve** (disabled for `delay`, 2 s in production); ctx ending closes it and returns false.
- [ ] **Step 1: Tests:** `TestApprovalDialogApprove` (post a click on Approve after the delay → true), `TestApprovalDialogApproveDisabledEarly` (click before the delay → ignored), `TestApprovalDialogCtx` (ctx cancel → false, window gone), `TestApprovalTextFullBody` (a 70-line script appears whole; control and bidi characters still escaped).
- [ ] **Step 2–4:** run → FAIL, implement, run → PASS. **Step 5: Commit** `feat(supporter): scrollable approval dialog`

### Task 8: Supporter live feed, Stop and switch to Supervised (added 01:15 — spec §7.5 "Auto mode: … the human sees a live feed of commands and can stop the agent or end the session instantly")

**Files:**
- Modify: `internal/proto/proto.go` (+ test), `internal/helper/session.go` (+ test), `internal/helper/window_windows.go`, `internal/helper/console_windows.go`, `internal/i18n/i18n.go`
- Modify: `internal/supporter/client.go` / `requests.go` / `manager.go` (+ tests)
- Create: `internal/supporter/feed.go` (portable event model + test), `internal/supporter/feedwin_windows.go` (+ test), `feedwin_other.go` (no-op)
- Modify: `cmd/supporter/main.go` (`mcp` opens the feed window; `--no-window` turns it off)

**Interfaces — Produces:**
```go
// proto
const TCancel = "cancel"     // Envelope.ID = the ID of the request to stop; no body; no reply of its own
const TSetMode = "set_mode"  // body SetMode; reply TModeSet with the same ID
type SetMode struct { Mode Mode `json:"mode"` }   // only "supervised" is accepted (Auto → Supervised); anything else → error{"only supervised can be set"}
const TModeSet = "mode_set"; type ModeSet struct { Mode Mode `json:"mode"` }
// helper: UI gains ModeChanged(mode proto.Mode) (banner/console text update)
// supporter
type FeedEvent struct { Time time.Time; SessionID, Computer string; Op, Detail, Outcome string; Mode proto.Mode; Ended bool }
type Feed struct{ … }                                  // fan-out of events; Subscribe() (<-chan FeedEvent, func()); keeps the last 500 for late subscribers
func (m *Manager) Feed() *Feed                         // every request start ("running"), result ("ok", "exit 1", "declined", "error: …", "stopped"), connect, mode change, end
func (s *Session) StopCurrent(ctx context.Context) error   // sends cancel for the in-flight request ID; no-op if idle
func (s *Session) SetSupervised(ctx context.Context) error // Auto → Supervised; Hello().Mode reflects it
```
The helper handles `cancel` and `set_mode` in its main loop even while busy: `cancel` with the running request's ID cancels its work context, and the request is answered with `error{"stopped by the supporter"}`; a `cancel` for any other ID is ignored. `set_mode supervised` switches the mode for all later requests (a request already running is not affected), logs a helpee activity line (i18n `act_mode_supervised`: "Changes now need the supporter's approval" / "Änderungen brauchen jetzt die Freigabe des Helfers") and calls `UI.ModeChanged`.

Feed window (winui, TopMost off, 720×420 DIPs, title "RemoteHelp – activity"): one ListBox of `15:04:05  s1  PC-NAME  run  Get-Service …  → ok` lines (detail escaped with `visible()`, one line, ≤ 120 chars), buttons **Stop current command**, **Require approval (Supervised)**, **End session** acting on the session selected in a session ComboBox-free design: the buttons act on the session of the selected feed line, or on the only open session. `supporter mcp` opens it on its own locked thread when the first session connects; closing it just hides it until the next session connects. The agent has no tool for any of this.
- [ ] **Step 1: Tests:** proto round-trip for SetMode/ModeSet; helper `TestCancelStopsRunningCommand` (executor blocks until ctx done → reply `error{"stopped by the supporter"}`, next run works), `TestCancelOtherIDIgnored`, `TestSetModeSupervised` (Auto session; after set_mode, a non-read-only run gets approval_required; activity + ModeChanged called), `TestSetModeAutoRejected`; supporter `TestStopCurrent` (real helper, blocking fake exec; Run returns an error mentioning "stopped"), `TestSetSupervised`, `TestFeedEvents` (connect, running, ok, declined, ended in order; late subscriber gets the backlog); feed window `TestFeedWindowLines` and `TestFeedWindowStopButton` (real hidden window, simulated click calls StopCurrent on the right session).
- [ ] **Step 2–4:** run → FAIL, implement, run `go test ./... && go vet ./...` → PASS. **Step 5: Commit** `feat: supporter live feed with Stop, Require approval and End`

### Task 9: End-to-end tests and docs

**Files:**
- Modify: `internal/e2e/e2e_test.go`, `README.md`, `docs/superpowers/2026-11-20-m1-followups.md`, `scripts/start-local.ps1` (hint text only)

- [ ] **Step 1: Tests:** `TestE2EFileTools` (real helper file tools over relay + encryption: write in Auto mode, read back, list); `TestE2EScreenshotFlow` (fake capture; off → ErrScreenViewOff; AskScreenView with allowing UI → screenshot succeeds); `TestE2ESystemInfo` (fake SystemInfo JSON passes through).
- [ ] **Step 2: Run** `go test ./...` → PASS.
- [ ] **Step 3: Docs:** README: agent tools list, `note`, screen view, helpee instructions now "click **Erlauben**/**Allow**" and the window, `--console` / `--no-admin`, smoke test steps for the window, screenshot (toggle on/off), write_file approval dialog. Follow-ups: tick what M2 resolved, add what this milestone deferred (Decision 11 and review findings).
- [ ] **Step 4: Commit** `test(e2e),docs: M2 tools, helper window and live feed` (README also covers the feed window, Stop and Require approval). Do not push; the controller pushes after the final review.
