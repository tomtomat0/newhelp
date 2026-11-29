# Modern Look and One-File Installer Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give every RemoteHelp window a clean, modern look (light/dark/high contrast), a start screen shown before UAC, an install/uninstall wizard, one styled dialog instead of message boxes, and an app icon with version information.

**Architecture:** Keep `internal/winui` and real Win32 child windows. Paint them ourselves: palette tokens, GDI+ through `gdiplus.dll`'s flat API for rounded shapes, comctl32 custom draw for check boxes, and owner draw for buttons and the list. Screens in `internal/helper`, `internal/agent` and `internal/supporter` then only change how they build and lay out controls. A standard-library tool writes the icon and version resources into a `.syso` at build time.

**Tech Stack:** Go 1.27, `golang.org/x/sys/windows` (syscall to user32, gdi32, gdiplus, dwmapi, uxtheme, advapi32), standard `image`/`image/png`, PowerShell build script.

**Spec:** `docs/superpowers/specs/2026-11-29-remotehelp-modern-ui-design.md` (read it; the mockup is `docs/superpowers/ui-mockups/light-all-screens.html`).

## Global Constraints

- Windows 10 1809+ and Windows 11; Go, **no cgo, no new Go modules** (go.mod `require` lists must not change); `bin\helper.exe` from `build.ps1` ≤ 12 MB.
- German and English for everything the client sees; **existing i18n texts and keys unchanged**; new keys are exactly the ones this plan lists.
- Consent questions: two **secondary** buttons, **no default button**, Enter does nothing, Esc declines, Allow greyed for `AllowDelay`/`PermanentAllowDelay` (unchanged values) with a clearly different disabled look.
- Supporter-supplied text is plain text in static/edit controls only. Nothing is parsed as markup.
- The same exe runs as the elevated one-time helper, the LocalSystem `service` (shows nothing), the unelevated `agent` and the install/uninstall roles. **No application manifest** is added.
- Palette tokens are exactly the spec's table. Fonts: "Segoe UI Variable Display" (titles, code) / "Segoe UI Variable Text" (rest) when installed, else "Segoe UI". Sizes in DIPs: title 22 semibold, heading 16 semibold, body 14, small 12, code 40 semibold. Radii: 8 (cards, choices, code box, windows), 6 (buttons), 4 (check boxes). 1 px borders scaled with DPI. No shadows, blur or gradients.
- High contrast on: system colours only (`COLOR_WINDOW`, `COLOR_WINDOWTEXT`, `COLOR_HIGHLIGHT`, `COLOR_HIGHLIGHTTEXT`, `COLOR_GRAYTEXT`, `COLOR_BTNFACE`), every control keeps a visible border.
- Keyboard: tab order and keyboard use stay native; a 2 px accent focus ring when focus came from the keyboard (`WM_UPDATEUISTATE` / `UISF_HIDEFOCUS`).
- All existing tests keep passing (only layout numbers may change); `go vet ./...` clean on Windows and with `GOOS=linux`.
- Commits on `main`, no push. No attribution lines in commit messages.

## Review Focus

1. Windows switches between light, dark or high contrast while a RemoteHelp window is open: the window repaints in the new palette at once (Task 1 test `TestSettingChangeRepaints`).
2. Long German texts and long supporter names or notes at 200 % scaling: text wraps inside its card, and no control overlaps another or leaves the window (Tasks 9–11 tests using `winui.Overlaps`).
3. Allow during its greyed delay, and keyboard focus on owner-drawn buttons: the disabled look differs from the enabled look, and the focus ring is drawn for keyboard focus (Task 2 tests `TestButtonColorsDisabledDiffer`, `TestFocusRingFromKeyboard`).
4. UAC cancelled on the start screen or on the install/uninstall confirm page: the window stays, shows `admin_needed`, and a second click tries again (Task 8 test `TestStartElevationCancelled`).
5. Windows 10 without Segoe UI Variable, DWM attributes that fail, an exe without icon resources (every test binary): fallbacks without errors (Task 1 `TestChooseFaceFallback`, Task 5 `TestAppIconFallback`).

---

### Task 1: Palette, fonts and window frame

**Files:**
- Create: `internal/winui/theme.go` (portable: tokens, choice logic), `internal/winui/theme_windows.go` (registry, SPI, DWM, font lookup), `internal/winui/theme_test.go`, `internal/winui/theme_windows_test.go`
- Modify: `internal/winui/winui_windows.go` (background, `WM_SETTINGCHANGE`/`WM_SYSCOLORCHANGE`/`WM_THEMECHANGED`, `ctlColor`), `internal/winui/controls_windows.go` (`SetStyle`, `SetMuted`)

**Interfaces:**
- Produces:
  - `type Palette struct { Background, Surface, AccentSurface, Border, Divider, Text, Muted, Accent, OnAccent, Success, SuccessBG, SuccessText, Danger, DisabledText, DisabledBorder uint32; Dark, HighContrast bool }` (colours are COLORREF `0x00BBGGRR`)
  - `func RGB(r, g, b uint8) uint32`
  - `func LightPalette() Palette`, `func DarkPalette() Palette`, `func HighContrastPalette(sys func(index int) uint32) Palette`
  - `func choosePalette(highContrast, appsLight bool, sys func(int) uint32) Palette`
  - `func CurrentPalette() Palette` (Windows: `SPI_GETHIGHCONTRAST`, `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme`, missing value = light)
  - `func SetPaletteForTest(p *Palette)` (nil clears; every window repaints)
  - `func (w *Window) Palette() Palette`
  - `type TextStyle int` with `StyleBody`, `StyleSmall`, `StyleHeading`, `StyleTitle`, `StyleCode`, `StyleMono` (Consolas 13)
  - `func chooseFace(display bool, has func(face string) bool) string`
  - `func (c *Control) SetStyle(s TextStyle)`, `func (c *Control) SetMuted(on bool)`

- [ ] **Step 1: Write failing tests** in `theme_test.go`:
  - `TestPaletteTokens`: `LightPalette().Accent == RGB(0x1A,0x73,0xE8)`, `.Background == RGB(0xFF,0xFF,0xFF)`, `.Danger == RGB(0xCF,0x22,0x2E)`; `DarkPalette().Background == RGB(0x1F,0x1F,0x1F)`, `.Accent == RGB(0x4C,0x8D,0xF6)`, `.Dark`. Check every token of both columns of the spec's table.
  - `TestChoosePalette`: (hc=false, light=true) → Light; (false, false) → Dark; (true, any) → `HighContrast` true with `Background == sys(COLOR_WINDOW)`, `Text == sys(COLOR_WINDOWTEXT)`, `Accent == sys(COLOR_HIGHLIGHT)`, `OnAccent == sys(COLOR_HIGHLIGHTTEXT)`, `DisabledText == sys(COLOR_GRAYTEXT)`, `Surface == sys(COLOR_BTNFACE)`.
  - `TestChooseFaceFallback`: `has` returns false for everything → "Segoe UI" for both; `has("Segoe UI Variable Display")` true → that face when display=true; "Segoe UI Variable Text" when display=false and it exists.
- [ ] **Step 2: Run** `go test ./internal/winui -run "TestPalette|TestChoose"`. Expected: FAIL (undefined).
- [ ] **Step 3: Implement** `theme.go`. Implement `theme_windows.go`:
  - Windows paint their client background with `Palette().Background` (`WM_ERASEBKGND`).
  - `ctlColor` uses the palette: `Text`, or `Muted` for muted labels.
  - `applyFrame(hwnd)` sets `DWMWA_USE_IMMERSIVE_DARK_MODE` (20), `DWMWA_WINDOW_CORNER_PREFERENCE` (33, `DWMWCP_ROUND`) and `DWMWA_CAPTION_COLOR` (35 = Background; skipped in high contrast). Ignore the errors these return on Windows 10.
  - On `WM_SETTINGCHANGE` with lParam "ImmersiveColorSet", `WM_SYSCOLORCHANGE` or `WM_THEMECHANGED`: reload the palette, re-apply the frame, `InvalidateRect(…, TRUE)` the window and every control.
  - Fonts: one cached `HFONT` per (style, dpi). Look faces up with `EnumFontFamiliesExW` once.
  - Keep `SetFont`, `SetFontFace` and `SetColors` working (screens migrate later).
- [ ] **Step 4: Add** `theme_windows_test.go`:
  - `TestSettingChangeRepaints`: a hidden window; `SetPaletteForTest(&dark)`; send `WM_SETTINGCHANGE` with "ImmersiveColorSet"; assert `w.Palette().Dark`.
  - `TestStyleFonts`: `SetStyle(StyleTitle)` gives a font whose `LOGFONT.lfHeight` is −22 at 96 DPI and weight 600.
- [ ] **Step 5: Run** `go test ./internal/winui`. Expected: all PASS, old tests included.
- [ ] **Step 6: Commit** `feat(winui): light, dark and high-contrast palettes, type scale, Windows 11 frame`

### Task 2: Drawing, buttons and check boxes

**Files:**
- Create: `internal/winui/draw_windows.go` (GDI+ flat API: startup once per process, rounded-rect fill/stroke, ring arc, anti-aliased), `internal/winui/button_windows.go`, `internal/winui/button_windows_test.go`, `internal/winui/button_test.go` (portable colour logic)
- Modify: `internal/winui/controls_windows.go` (`Button`/`CheckBox` create owner-draw / custom-draw controls), `internal/winui/winui_windows.go` (`WM_DRAWITEM`, `WM_NOTIFY` `NM_CUSTOMDRAW`, hover tracking via subclass + `TrackMouseEvent`)

**Interfaces:**
- Consumes: `Palette`, `TextStyle` (Task 1).
- Produces:
  - `type ButtonKind int` with `Secondary` (default for every `Button`), `Primary`, `Danger`, `Choice`
  - `func (c *Control) SetKind(k ButtonKind)`, `func (c *Control) Kind() ButtonKind`
  - `func (c *Control) SetShield(on bool)` (draws the system shield icon `IDI_SHIELD` 32518 at small-icon size before the text)
  - `func (c *Control) SetDescription(s string)` (`Choice` only: a muted second line; the window text, and so the accessible name, stays the title)
  - `type buttonState struct{ Disabled, Hover, Pressed, Focus bool }`
  - `func buttonColors(p Palette, k ButtonKind, s buttonState) (fill, border, text uint32)`
  - `func (w *Window) TabOrder() []string` (window texts of visible, enabled `WS_TABSTOP` controls in tab order)
  - `func fillRoundRect(hdc uintptr, r rect, radius int, fill uint32)`, `func strokeRoundRect(hdc uintptr, r rect, radius, width int, color uint32)` (used by Tasks 3, 9–11)

- [ ] **Step 1: Write failing tests:**
  - `TestButtonColorsDisabledDiffer` (portable): for every kind and for Light, Dark and a high-contrast palette, the disabled `(fill, text)` differs from the enabled `(fill, text)`, and the disabled text is `p.DisabledText`.
  - `TestButtonColorsKinds`: Primary fill `p.Accent`, text `p.OnAccent`; Secondary fill `p.Surface`, border `p.Border`; Danger text and border `p.Danger`. Hover/pressed fills differ from rest and from each other (not in high contrast, where hover uses `p.Accent` as the border).
  - `button_windows_test.go`:
    - `TestButtonsKeepBehaviour`: `Click()` still calls `onClick`; Enter does nothing with no default; a disabled button ignores `Click()`; check box `Checked()` toggles on a click (`BM_CLICK`) and `SetChecked` works.
    - `TestFocusRingFromKeyboard`: after `WM_UPDATEUISTATE(UIS_CLEAR, UISF_HIDEFOCUS)` and focus, the button's `drawFocus` flag (an unexported field set in the draw path) is true; after a mouse click without that message it is false.
    - `TestTabOrder`: three buttons and a check box → their texts in creation order; a hidden or disabled one is left out.
- [ ] **Step 2: Run** `go test ./internal/winui -run "TestButton|TestFocus|TestTab"`. Expected: FAIL.
- [ ] **Step 3: Implement.**
  - Buttons: `BS_OWNERDRAW | WS_TABSTOP`, painted on `WM_DRAWITEM`, double-buffered through a memory DC. Hover comes from a subclass (`SetWindowSubclass`, comctl32) with `TrackMouseEvent`. Text is centred, or for `Choice` left-aligned as a 32 DIP glyph square plus title (body semibold) plus description (small muted).
  - Check boxes stay `BS_AUTOCHECKBOX`. Paint them in `NM_CUSTOMDRAW` at `CDDS_PREPAINT` and return `CDRF_SKIPDEFAULT`: a 16 DIP box, radius 4, border `p.Border` (accent fill with a white tick when checked), then the label in `p.Text`.
  - Owner draw drops `BS_DEFPUSHBUTTON`. Keep `SetDefault`/`IsDefault` working through `DM_GETDEFID` as today.
- [ ] **Step 4: Run** `go test ./internal/winui ./internal/helper ./internal/agent ./internal/supporter`. Expected: all PASS.
- [ ] **Step 5: Commit** `feat(winui): owner-drawn buttons and check boxes with kinds, shield and focus ring`

### Task 3: Cards, pill, steps, list, capture and test hooks

**Files:**
- Create: `internal/winui/surface_windows.go`, `internal/winui/steps_windows.go`, `internal/winui/capture_windows.go`, `internal/winui/surface_windows_test.go`
- Modify: `internal/winui/controls_windows.go` (owner-drawn list box), `internal/winui/winui_windows.go` (paint cards on `WM_PAINT`; `ctlColor` gives a control the card colour when its rectangle lies inside a visible card)

**Interfaces:**
- Consumes: Tasks 1–2.
- Produces:
  - `type CardKind int` with `CardSurface`, `CardAccent` (AccentSurface fill, Accent border), `CardOutline` (Background fill, Border border)
  - `func (w *Window) Card(x, y, cx, cy int, k CardKind) *Card`; `func (c *Card) Move(x, y, cx, cy int)`; `func (c *Card) Show(on bool)`; `func (c *Card) Visible() bool`
  - `func (w *Window) Pill(x, y, cx, cy int, text string) *Control` (SuccessBG fill, SuccessText, fully rounded, a dot before the text; `SetText` works)
  - `type StepState int` with `StepTodo`, `StepRunning`, `StepDone`, `StepFailed`
  - `func (w *Window) Steps(x, y, cx int, labels []string) *Steps`; `func (s *Steps) Set(i int, st StepState)`; `func (s *Steps) State(i int) StepState`; `func (s *Steps) Show(on bool)`. Each row is a label with a 18 DIP marker: done = Success circle with a tick, running = an accent ring segment advanced by a 80 ms timer, todo = Border ring, failed = Danger circle with a cross.
  - `ListBox` becomes `LBS_OWNERDRAWFIXED | LBS_HASSTRINGS`, with no client edge. Its parent paints the rounded `Border` outline. Rows are 28 DIP high with a `Divider` line between them. A row starting with `HH:MM` and a space draws that time in `Muted`. `AddLine`, `Lines`, `Selected` and `Select` are unchanged.
  - `func Capture(w *Window, path string) error` (PNG of the whole window via `PrintWindow(PW_RENDERFULLCONTENT)`)
  - `func SetDPIForTest(dpi uint32)` (0 clears; new windows use it instead of the monitor DPI)
  - `func Overlaps(w *Window) []string` (pairs of visible controls whose rectangles intersect, or that stick out of the client area, as "A|B" texts; cards are not controls)
- [ ] **Step 1: Write failing tests** in `surface_windows_test.go`:
  - `TestLabelInCardGetsCardColour`: a label inside a `CardAccent` → `ctlColor` background `p.AccentSurface`; the same label outside any card → `p.Background`; hidden card → `p.Background`.
  - `TestStepsStates`: three steps; `Set(1, StepRunning)` → `State(1) == StepRunning`, others `StepTodo`; the running timer stops once no step is running.
  - `TestListLinesUnchanged`: `AddLine("02:44 Geprüft: x")` twice → `Lines()` returns both unchanged.
  - `TestOverlaps`: two buttons at the same place → one pair; side by side → none; a button past the right edge → reported.
  - `TestCapturePNG`: a shown off-screen window with a card and a button → `Capture` writes a PNG that decodes to the window's pixel size.
  - `TestDPIForTest`: `SetDPIForTest(192)` → a new window's `px(10) == 20`.
- [ ] **Step 2: Run** `go test ./internal/winui -run "TestLabelInCard|TestSteps|TestList|TestOverlaps|TestCapture|TestDPIFor"`. Expected: FAIL.
- [ ] **Step 3: Implement** as specified.
- [ ] **Step 4: Run** `go test ./internal/...`. Expected: all PASS.
- [ ] **Step 5: Commit** `feat(winui): cards, pill, step list, owner-drawn list, capture and layout checks`

### Task 4: One styled dialog instead of message boxes

**Files:**
- Create: `internal/winui/dialog_windows.go`, `internal/winui/dialog_windows_test.go`
- Modify: `internal/winui/winui_windows.go` (`MessageBox` reimplemented on `Dialog`), `internal/i18n/i18n.go` (new keys `ok`, `yes`, `no`)

**Interfaces:**
- Consumes: Tasks 1–3.
- Produces:
  - `type DialogIcon int` with `DialogNone`, `DialogInfo`, `DialogWarning`, `DialogError`, `DialogQuestion` (a 4 DIP coloured bar left of the heading: Accent / `RGB(0x9A,0x67,0x00)` / Danger / Accent)
  - `type DialogButton struct { Text string; Kind ButtonKind; Result int }`
  - `type DialogSpec struct { Title, Heading, Text string; Icon DialogIcon; Buttons []DialogButton; CancelResult int; TopMost bool }`
  - `func Dialog(owner *Window, s DialogSpec) int`. Blocks; callable from any goroutine (locks its own OS thread, own window, own message loop). With an owner: the owner is disabled while open and the dialog is centred on it. Without one: centred on the screen, topmost if `TopMost`. Esc and the close box return `CancelResult`. No default button. Width 400 DIPs; height fits the wrapped text up to 70 % of the work area, the text scrolling in a read-only edit box beyond that. Buttons right-aligned, in the order given.
  - `func SetLanguage(lang string)` (for OK/Yes/No; unset → `i18n.Detect()`)
  - `MessageBox(owner, title, text, flags)` keeps its signature and return values:
    - `MBOK` → [OK Primary → IDOK], cancel IDOK;
    - `MBYesNo` → [No Secondary → IDNo, Yes Primary → IDYes], cancel IDNo;
    - `MBIconError/Warning/Information` → the matching icon;
    - `MBTopMost`/`MBSetForeground` → TopMost and foreground;
    - `MBDefButton2` is ignored (no default buttons).
  - `var dialogOpened func(d *dialogWin)` (test hook, unexported) and `func (d *dialogWin) press(result int)`
- New i18n keys:

| key | en | de |
|---|---|---|
| `ok` | OK | OK |
| `yes` | Yes | Ja |
| `no` | No | Nein |

- [ ] **Step 1: Write failing tests:**
  - `TestDialogResult`: the hook presses the second button → `Dialog` returns its Result.
  - `TestDialogEscAndClose`: Esc (`WM_COMMAND IDCANCEL`) → CancelResult; `WM_CLOSE` → CancelResult.
  - `TestDialogNoDefault`: Enter (`WM_COMMAND IDOK`) → still open.
  - `TestDialogFromGoroutine`: call from a fresh goroutine with no window → returns.
  - `TestMessageBoxMapping`: `MBYesNo|MBIconWarning` → buttons texts `[no, yes]` in the language set by `SetLanguage("de")` = `["Nein","Ja"]`, Esc → `IDNo`; `MBOK` → `["OK"]`.
  - `TestDialogOwnerDisabled`: with an owner window, `IsWindowEnabled(owner)` false while open and true after.
  - `TestDialogLongText`: 5 000 characters of text → the dialog height stays ≤ 70 % of the work area and `Overlaps` is empty.
- [ ] **Step 2: Run** `go test ./internal/winui -run "TestDialog|TestMessageBox"`. Expected: FAIL.
- [ ] **Step 3: Implement.** Call `SetLanguage(lang)` in each role in `cmd/helper` (`run`, `runInstall`, `runUninstall`, `runFinishUninstall`, `runAgent`) and in `cmd/supporter` where the language is known (`en`).
- [ ] **Step 4: Run** `go test ./...`. Expected: all PASS.
- [ ] **Step 5: Commit** `feat(winui): styled dialog replaces Windows message boxes`

### Task 5: App icon, version resource and the client download name

**Files:**
- Create: `internal/winres/icon.go` (supersampling rasterizer: rounded rect, circle, ring, arc; 4×4 samples per pixel), `internal/winres/ico.go`, `internal/winres/coff.go`, `internal/winres/winres_test.go`, `cmd/mkwinres/main.go`, `internal/winui/icon_windows.go`, `internal/winui/icon_windows_test.go`
- Modify: `scripts/build.ps1`, `internal/winui/winui_windows.go` (class icons), `internal/winui/tray_windows.go` (tray icons)

**Interfaces:**
- Produces:
  - `func DrawIcon(size int, connected bool) *image.RGBA`. Accent-blue (#1A73E8) square with radius `size*0.22`. A white ring centred at (0.45, 0.55)·size with radius 0.22·size and stroke 0.09·size. A white arc of 90° centred on the ring, radius 0.36·size, opening to the top-right. Connected: a #1A7F37 dot of radius 0.17·size with a 0.05·size white border, at (0.78, 0.78)·size.
  - `func ICO(images []*image.RGBA) ([]byte, error)` (every entry PNG-encoded)
  - `type VersionInfo struct { Version, FileDescription, ProductName, CompanyName, OriginalFilename string }`. `Version` is "X.Y.Z"; it becomes FILEVERSION X,Y,Z,0, and the string table is 040904B0.
  - `type IconGroup struct { ID uint16; Images []*image.RGBA }`
  - `func Syso(groups []IconGroup, v VersionInfo) ([]byte, error)`: an AMD64 COFF object with a `.rsrc` section holding RT_ICON entries (IDs from 1 upward), RT_GROUP_ICON (the group IDs) and RT_VERSION (ID 1, language 0x0409).
  - `cmd/mkwinres -version X.Y.Z -desc TEXT -orig NAME -connected -out FILE`: groups 1 (app) and, with `-connected`, 2 (connected) at sizes 16, 20, 24, 32, 40, 48, 64, 256.
  - `func appIcon(group uint16, size int) uintptr` (`LoadImageW` from the exe's module; falls back to `IDI_APPLICATION` for group 1 and `IDI_INFORMATION` for group 2). Window classes use group 1 (big and small). Tray: `TrayIdle` → group 1, `TrayConnected` → group 2, at `GetSystemMetricsForDpi(SM_CXSMICON)`.
- `build.ps1`:
  - Before building helper, run `go run ./cmd/mkwinres -version $Version -desc RemoteHelp -orig helper.exe -connected -out cmd/helper/rsrc_windows_amd64.syso`. For supporter, run it with `-desc "RemoteHelp Supporter" -orig supporter.exe -out cmd/supporter/rsrc_windows_amd64.syso`.
  - Delete both `.syso` files after the build (they are git-ignored).
  - After building, copy `bin\helper.exe` to `bin\RemoteHelp.exe` and print its size too. `-Release` keeps `helper.exe` as today.
- [ ] **Step 1: Write failing tests** (`winres_test.go`, portable):
  - `TestDrawIcon`: size 32 → corner pixel (0,0) transparent; centre of the ring's stroke white; (16, 2) accent blue.
  - `TestDrawIconConnected`: the pixel at (0.78·256, 0.78·256) is green.
  - `TestICORoundTrip`: `ICO` of sizes 16 and 256 → the header count is 2; each directory entry points to bytes that `png.Decode` reads at the right size (256 is stored as 0 in the directory).
  - `TestSysoRoundTrip`: parse the COFF back (machine 0x8664, one `.rsrc` section, resource directory types 3, 14 and 16). Group 2 exists when given. The version block contains UTF-16 "FileDescription" → "RemoteHelp" and "FileVersion" → "1.2.3.0", and the fixed file info has FileVersionMS 0x00010002 and LS 0x00030000.
  - `TestSysoBadVersion`: "1.2" → error.
  - `icon_windows_test.go` `TestAppIconFallback`: in the test binary (no resources) `appIcon(1, 32)` and `appIcon(2, 16)` return non-zero handles.
- [ ] **Step 2: Run** `go test ./internal/winres ./internal/winui -run "Icon|ICO|Syso"`. Expected: FAIL.
- [ ] **Step 3: Implement.** Resource directory layout follows the PE/COFF spec: three directory levels (type, name, language); data entries' RVAs relocated with `IMAGE_REL_AMD64_ADDR32NB` relocations against the section symbol.
- [ ] **Step 4: Run** `go test ./internal/winres ./internal/winui`, then `.\scripts\build.ps1 -Version 1.0.0`. Then run `(Get-Item bin\helper.exe).VersionInfo | Format-List FileDescription,FileVersion` and check the icon in Explorer. Expected: tests PASS; "RemoteHelp", "1.0.0.0"; `bin\RemoteHelp.exe` exists; `bin\helper.exe` ≤ 12 MB; `git status` shows no `.syso`.
- [ ] **Step 5: Commit** `feat: app icon and version resource; RemoteHelp.exe as the client download`

### Task 6: Install and uninstall report their steps

**Files:**
- Modify: `internal/install/install.go`, `internal/install/install_test.go`, callers in `cmd/helper/setup.go` and `cmd/helper/permanent.go` (pass `nil` for now)

**Interfaces:**
- Produces:
  - `type Step int`; install steps `StepCopy Step = 0`, `StepShortcut = 1`, `StepEntry = 2`; uninstall steps `UStepService Step = 0`, `UStepAccess = 1`, `UStepShortcuts = 2`, `UStepEntry = 3`
  - `func Install(sys System, self, version, lang, relay string, progress func(Step)) error`: `progress` (nil allowed) is called after each step completes, also when the step had nothing to do. The order is copy, shortcut, entry: create the shortcut **before** `SetUninstallEntry`, as today. The entry is computed earlier as today.
  - `func Uninstall(sys System, store device.Store, forget func(context.Context, device.State) error, progress func(Step)) error`: steps in order:
    - service: stop and delete;
    - access: forget, delete the device state, remove the data files;
    - shortcuts;
    - entry.

    `progress` is called after each group even when it failed. It returns every error, as today.
- [ ] **Step 1: Write failing tests:**
  - `TestInstallProgressOrder`: fake system → progress `[0 1 2]`.
  - `TestInstallProgressSameFile`: self == installed exe → still `[0 1 2]`.
  - `TestInstallTwiceSafe`: `Install` twice on the same fake → both nil, one shortcut and one entry, file copied once per call (or skipped when the hash is the same).
  - `TestInstallFailStopsProgress`: CreateShortcut fails → progress `[0]` and an error.
  - `TestUninstallProgressOrder`: `[0 1 2 3]`.
  - `TestUninstallProgressOnFailure`: DeleteService fails → progress still `[0 1 2 3]` and the error is returned.
- [ ] **Step 2: Run** `go test ./internal/install -run "Progress|Twice|FailStops"`. Expected: FAIL.
- [ ] **Step 3: Implement**; update callers with `nil`.
- [ ] **Step 4: Run** `go test ./internal/install ./cmd/helper ./internal/e2e`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(install): install and uninstall report each step`

### Task 7: Setup window (start screen and wizard pages)

**Files:**
- Create: `internal/helper/setupwin_windows.go`, `internal/helper/setupwin_windows_test.go`, `internal/helper/shelluser_windows.go`
- Modify: `internal/i18n/i18n.go` (keys below)

**Interfaces:**
- Consumes: Tasks 1–4 (winui), Task 6 step constants (labels only).
- Produces:
  - `type SetupPage int` with `PageStart`, `PageInstallConfirm`, `PageUninstallConfirm`, `PageProgress`, `PageDone`, `PageFailed`
  - `type SetupOptions struct { Lang, Version string; X, Y int /* top-left in pixels; both 0 = centre */; Hidden bool }`
  - `func NewSetupWindow(o SetupOptions) (*SetupWindow, error)`: 440 × 380 DIPs. Every method is safe from any goroutine (posts to the UI thread).
  - `func (s *SetupWindow) ShowStart(showInstall bool, onHelp, onInstall func())`:
    - title "RemoteHelp" (StyleTitle), `start_sub` (muted);
    - Choice buttons `start_help`/`start_help_desc` and, if `showInstall`, `start_install`/`start_install_desc`;
    - footer `version` (small, muted). Focus on the first choice; no default.
  - `func (s *SetupWindow) ShowInstallConfirm(dir string, onInstall, onCancel func())`:
    - `inst_title`, `inst_text`, `inst_location` with dir (small, muted);
    - buttons [`cancel` Secondary, `inst_button` Primary + shield].
  - `func (s *SetupWindow) ShowUninstallConfirm(onRemove, onCancel func())`: `uninst_title`, `uninst_text`, buttons [`cancel` Secondary, `uninst_button` Danger + shield].
  - `func (s *SetupWindow) ShowProgress(title string, steps []string)`: the title and a `winui.Steps`, no buttons; the window cannot be closed (close box and Alt+F4 ignored) until another page shows.
  - `func (s *SetupWindow) SetStep(i int, st winui.StepState)`
  - `func (s *SetupWindow) ShowDone(title, text, primary string, onPrimary, onClose func())`: buttons [`close` Secondary, primary Primary]; primary "" shows only `close` (as Primary).
  - `func (s *SetupWindow) ShowFailed(title, text string, onRetry, onClose func())`: the title in Danger; buttons [`close` Secondary, `try_again` Primary].
  - `func (s *SetupWindow) ShowNotice(text string)`: a warning line above the buttons of the current page (UAC cancelled); cleared on the next page.
  - `func (s *SetupWindow) Page() SetupPage`, `func (s *SetupWindow) Position() (x, y int)`, `func (s *SetupWindow) Loop()`, `func (s *SetupWindow) Destroy()`, `func (s *SetupWindow) Done() <-chan struct{}`, `func (s *SetupWindow) Window() *winui.Window` (for tests and shots)
  - Closing the window on Start, either confirm page, Done or Failed calls that page's cancel/close callback (Start: none, the window goes).
  - `func StartAsShellUser(exe string, args []string) error`: `GetShellWindow` → `GetWindowThreadProcessId` → `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` → `OpenProcessToken(TOKEN_DUPLICATE|TOKEN_QUERY|TOKEN_ASSIGN_PRIMARY)` → `DuplicateTokenEx(TokenPrimary)` → `CreateProcessWithTokenW(LOGON_WITH_PROFILE=0, …)` with a quoted command line. Returns an error if there is no shell window.
- New i18n keys (both languages, exactly):

| key | en | de |
|---|---|---|
| `start_sub` | What would you like to do? | Was möchten Sie tun? |
| `start_help` | Get help now | Jetzt Hilfe bekommen |
| `start_help_desc` | Your supporter connects to this PC once. | Ihr Helfer verbindet sich einmalig mit diesem PC. |
| `start_install` | Install on this PC | Auf diesem PC installieren |
| `start_install_desc` | For ongoing support. | Für dauerhafte Betreuung. |
| `version` | Version %s | Version %s |
| `cancel` | Cancel | Abbrechen |
| `close` | Close | Schließen |
| `try_again` | Try again | Erneut versuchen |
| `inst_title` | Install RemoteHelp | RemoteHelp installieren |
| `inst_text` | RemoteHelp will be installed in Program Files and added to the Start menu. Installing alone gives nobody access to this PC. | RemoteHelp wird unter „Programme“ installiert und im Startmenü eingetragen. Die Installation allein gibt niemandem Zugriff auf diesen PC. |
| `inst_location` | Location: %s | Ort: %s |
| `inst_button` | Install | Installieren |
| `inst_running` | Installing… | Wird installiert … |
| `inst_step_copy` | Copy the program | Programm kopieren |
| `inst_step_shortcut` | Add to the Start menu | Im Startmenü eintragen |
| `inst_step_entry` | Register in Apps & features | In „Apps & Features“ eintragen |
| `inst_done_title` | RemoteHelp is installed | RemoteHelp ist installiert |
| `open_app` | Open RemoteHelp | RemoteHelp öffnen |
| `inst_failed_title` | Installation failed | Installation fehlgeschlagen |
| `uninst_title` | Remove RemoteHelp | RemoteHelp entfernen |
| `uninst_text` | RemoteHelp and permanent access will be removed from this PC. The activity log stays. | RemoteHelp und der dauerhafte Zugang werden von diesem PC entfernt. Das Aktivitätsprotokoll bleibt erhalten. |
| `uninst_button` | Remove | Entfernen |
| `uninst_running` | Removing… | Wird entfernt … |
| `uninst_step_service` | Stop the background service | Hintergrunddienst beenden |
| `uninst_step_access` | Turn off permanent access | Dauerhaften Zugang ausschalten |
| `uninst_step_shortcuts` | Remove Start menu entries | Startmenü-Einträge entfernen |
| `uninst_step_entry` | Remove from Apps & features | Aus „Apps & Features“ entfernen |
| `uninst_done_title` | RemoteHelp was removed | RemoteHelp wurde entfernt |
| `uninst_failed_title` | Removal incomplete | Entfernen unvollständig |

  If a key with one of these names already exists with a different text, stop and report it (NEEDS_CONTEXT) instead of overwriting it.
- [ ] **Step 1: Write failing tests** (hidden windows, both languages):
  - `TestSetupStartChoices`:
    - `ShowStart(true, …)` → `TabOrder()` is `[start_help, start_install]` texts;
    - clicking the first calls onHelp; `ShowStart(false, …)` → only `start_help`;
    - no default button (Enter does nothing).
  - `TestSetupInstallConfirm`: buttons in tab order `[cancel, inst_button]`; the install button is Primary with a shield; Esc calls onCancel.
  - `TestSetupUninstallConfirm`: the remove button is Danger with a shield.
  - `TestSetupProgressNotClosable`: on PageProgress, `WM_CLOSE` leaves the window open; after `ShowDone`, `WM_CLOSE` calls onClose.
  - `TestSetupSteps`: `SetStep(0, StepDone)` → the Steps' `State(0)`.
  - `TestSetupNotice`: `ShowNotice("x")` shows a label with "x"; the next `Show…` hides it.
  - `TestSetupPosition`: `X: 300, Y: 200` → `Position()` returns (300, 200).
  - `TestSetupLongTextFits`: German, `ShowFailed` with a 600-character text at `SetDPIForTest(192)` → `winui.Overlaps` empty.
  - `TestI18nNewKeys` (in `internal/i18n`): every key in the table exists in both languages with exactly the table's text.
- [ ] **Step 2: Run** `go test ./internal/helper -run TestSetup` and `go test ./internal/i18n`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `go test ./internal/helper ./internal/i18n`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(helper): setup window with start screen and install/uninstall wizard pages`

### Task 8: Wire the start screen and the wizards into helper.exe

**Files:**
- Modify: `cmd/helper/main.go`, `cmd/helper/setup.go`, `cmd/helper/permanent.go`, `internal/helper/window_windows.go` (remove `SetInstall`, `showInstall`, `installClicked` and the install link; their tests), related tests
- Create: `cmd/helper/flow_windows.go` (pure argument helpers and the flows), `cmd/helper/flow_test.go`

**Interfaces:**
- Consumes:
  - `SetupWindow`, `StartAsShellUser` (Task 7);
  - `install.Install`/`Uninstall` with progress, and the `Step*`/`UStep*` constants (Task 6);
  - `winui.Dialog`/`MessageBox` (Task 4).
- Produces:
  - Hidden flags:
    - `--started` (one-time helper: skip the start screen);
    - `--at X,Y` (window top-left in pixels), on the one-time helper, `install` and `uninstall`;
    - `--wizard` on `install` and `uninstall`.
  - `func startedArgs(orig []string, x, y int) []string` (orig without any earlier `--started`/`--at`, plus `--started --at X,Y`)
  - `func installWizardArgs(relay, builtin, lang string, x, y int) []string` (`install --wizard --lang L --at X,Y`, plus `--relay R` only when `relay != builtin`)
  - `func uninstallWizardArgs(lang string, x, y int) []string`
  - `func parseAt(s string) (x, y int, err error)`
  - `type relauncher func(args []string) error` (production: `helper.RelaunchElevated`), injected into the flows so tests can fake `windows.ERROR_CANCELLED`.
- Flows (the spec's "Settled" items 1, 2, 3 and 5):
  - **`runWindow`:**
    - If `!noAdmin && !console && !IsElevated() && !started`, run `runStart` instead.
    - `runStart`: `SetupWindow.ShowStart(showInstall = !installedCopy())`.
    - Help → relaunch `startedArgs`. Success: destroy and return 0. `ERROR_CANCELLED`: `ShowNotice(admin_needed)`, stay. Other error: `ShowNotice(error_generic)`.
    - Install → `ShowInstallConfirm(install.Windows().ProgramDir())`. Install → relaunch `installWizardArgs`; success destroys; cancelled/error as above. Cancel → back to `ShowStart`.
    - Elevated with `--at`: the code window opens at that position.
  - **`runInstall --wizard`** (elevated; without `--wizard`, as today with `MessageBox` → dialog):
    - `ShowProgress(inst_running, [inst_step_copy, inst_step_shortcut, inst_step_entry])`;
    - step 0 Running; then on each progress callback: that step Done and the next Running; on error: the running step Failed.
    - Success → `ShowDone(inst_done_title, T(installed), T(open_app), open → StartAsShellUser(ExePath, shortcut args) then destroy; on its error just destroy)`.
    - Failure → `ShowFailed(inst_failed_title, Sprintf(install_failed, err), retry → run again)`.
  - **`runUninstall`:**
    - Unelevated → `ShowUninstallConfirm`. Remove → relaunch `uninstallWizardArgs`; Cancel → exit 0.
    - Elevated with `--wizard` → progress with the four `uninst_step_*` → `Uninstall(…, progress)` → `startFinish` → `ShowDone(uninst_done_title, Sprintf(uninstalled, DataDir()), "", …)`. On error → `ShowFailed(uninst_failed_title, Sprintf(error, err), retry, close)`.
    - Elevated without `--wizard` (old scripts): as today.
  - **`runFinishUninstall`:** no dialog on success; the error dialog stays.
  - **Code window:** the install link is gone.
- [ ] **Step 1: Write failing tests** (`flow_test.go`):
  - `TestStartedArgs`: `["--relay","ws://x","--started","--at","1,2"]` → `["--relay","ws://x","--started","--at","10,20"]` for (10,20).
  - `TestInstallWizardArgs`: relay == builtin → no `--relay`; relay differs → has it.
  - `TestParseAt`: "10,20" ok; "", "a,b", "1" → error; negative coordinates allowed (multi-monitor).
  - `TestStartElevationCancelled`: hidden `SetupWindow` + fake relauncher returning `windows.ERROR_CANCELLED` → after clicking Help the page is still `PageStart` and the notice is `admin_needed`; a second click calls the relauncher again.
  - `TestStartInstallCancelledReturnsToStart`: click Install → `PageInstallConfirm`; Cancel → `PageStart`.
  - `TestInstallWizardFailureRetry`: a fake installer failing once then succeeding → `PageFailed`, then after retry `PageDone`.
  - `TestStartHiddenForInstalledCopy`: `installedCopy` true → only the help choice.
- [ ] **Step 2: Run** `go test ./cmd/helper -run "Args|ParseAt|Start|InstallWizard"`. Expected: FAIL.
- [ ] **Step 3: Implement.** Make the flows take their collaborators (relauncher, installer func, uninstaller func, `installedCopy func() bool`, `startApp func(exe string, args []string) error`) so the tests need no admin rights.
- [ ] **Step 4: Run** `go test ./cmd/helper ./internal/helper ./internal/e2e`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(helper): start screen before UAC; install and uninstall wizards`

### Task 9: Restyle the one-time helper window

**Files:**
- Modify: `internal/helper/window_windows.go`, `internal/helper/window_windows_test.go`, `internal/helper/window_perm_windows_test.go`
- Create: `internal/helper/shots_windows_test.go` (`//go:build uishots`)

**Interfaces:**
- Consumes: Tasks 1–4.
- Produces: no new API. `WindowUI`'s exported methods and behaviour are unchanged; only construction and layout change. The window is 440 × 600 DIPs and follows the mockup screens 3, 4 and 5:
  - **Code state:** `code_title` as StyleTitle; `code_hint` muted; the code in a `CardSurface` with StyleCode, centred, shown as "1234 5678" (a space after the 4th digit, display only); the status line as small muted text; Close/End as a Secondary button bottom-right.
  - **Connected:** a `Pill` with the existing connected text (supporter name), the mode text muted next to it; the question in a `CardAccent` (heading StyleHeading, note muted, two Secondary buttons, Allow first); "Aktivität" (existing key) as StyleHeading 13; the owner-drawn list; the screen-view check box; End session as Danger, bottom-right.
  - **Permanent question:** the same `CardAccent` with the existing texts and check box.
  - Remove the old green banner (`ConnectedFG`/`ConnectedBG` stay defined in winui if other packages use them; delete them only when nothing does).
- [ ] **Step 1: Write failing tests:**
  - `TestWindowLayoutNoOverlap`: for each state (code, connected, question open, permanent question open), German, at DPI 96 and 192 (`SetDPIForTest`), with a 120-character supporter name and a 400-character note → `winui.Overlaps(u.w)` empty.
  - `TestWindowKinds`: End session is `Danger`; the Allow/Deny buttons are `Secondary`; no button is the default.
  - `TestWindowTabOrderConnected`: tab order with a question open is `[Allow, Deny, screen-view check box, End session]` (texts in the window's language).
  - `TestCodeDisplay`: `ShowCode("48210937")` → the code control's text "4821 0937".
  - Existing tests: update only layout numbers and the removed install link.
- [ ] **Step 2: Run** `go test ./internal/helper`. Expected: the new tests FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Add the `uishots` test** `TestShotsHelper`. With `RH_SHOTS_DIR` set, render:
  - each state and the setup window's pages (start, install confirm, progress mid-way, done, failed, uninstall confirm);
  - in light, dark and high contrast (`SetPaletteForTest`), at DPI 96 and 192;
  - into `$RH_SHOTS_DIR/helper-<state>-<palette>-<dpi>.png` via `winui.Capture`.

  It skips when the variable is unset.
- [ ] **Step 5: Run** `go test ./internal/helper` and `go test -tags uishots ./internal/helper -run TestShots` with `RH_SHOTS_DIR` set to a temp folder. Look at three of the PNGs (light 96 connected, dark 192 question, high contrast code) and compare them with the mockup. Expected: PASS; the shots match the mockup's layout.
- [ ] **Step 6: Commit** `feat(helper): modern look for the code and session window`

### Task 10: Restyle the session part (banner, activity, End, summary, fallback)

**Files:**
- Modify: `internal/agent/ui_windows.go`, `internal/agent/fallback_windows.go`, `internal/agent/ui_windows_test.go`
- Create: `internal/agent/shots_windows_test.go` (`//go:build uishots`)

**Interfaces:**
- Consumes: Tasks 1–4.
- Produces: no new API; `PartUI` behaviour unchanged. Per the mockup:
  - **Banner (screen 9):** Background fill, bottom border, Win11 rounded corners; a Success dot plus the existing connected text (semibold) and the mode muted; the screen-view check box; End session Danger. Still topmost and popup, same width rules.
  - **Activity window:** like Task 9's connected state.
  - **End confirmation (screen 7):** use `winui.Dialog` with the existing texts and buttons, in order:
    - Cancel (Secondary);
    - turn off access (Danger);
    - end only (Primary).

    Esc = Cancel. Keep the existing result handling.
  - **Summary (screen 6):** heading StyleHeading 18 with the existing text, the time and name line muted, the owner-drawn list, OK Primary.
  - **Turn-off confirmation, notices, fallback details:** `winui.Dialog` / `MessageBox` (already styled by Task 4).
- [ ] **Step 1: Write failing tests:**
  - `TestBannerNoOverlap`: German, at 96 and 192 DPI, with a 120-character name → `Overlaps` empty.
  - `TestEndConfirmButtons`: the hook sees three buttons with kinds `[Secondary, Danger, Primary]`; Esc → the cancel result (session continues).
  - `TestSummaryLayout`: 30 activity lines → `Overlaps` empty and OK is Primary.
  - Existing tests: update only layout numbers.
- [ ] **Step 2: Run** `go test ./internal/agent`. Expected: the new tests FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Add the `uishots` test** `TestShotsPart`: banner, activity with a question, End dialog, summary; same palette and DPI matrix; files `part-<state>-<palette>-<dpi>.png`.
- [ ] **Step 5: Run** `go test ./internal/agent` and the shots as in Task 9; look at the banner and the summary. Expected: PASS.
- [ ] **Step 6: Commit** `feat(agent): modern look for banner, activity, End confirmation and summary`

### Task 11: Restyle the supporter windows

**Files:**
- Modify: `internal/supporter/approvaldlg_windows.go`, `internal/supporter/feedwin_windows.go`, their tests, `internal/supporter/approve_windows.go`
- Create: `internal/supporter/shots_windows_test.go` (`//go:build uishots`)

**Interfaces:**
- Consumes: Tasks 1–4.
- Produces: no new API; behaviour unchanged (Approve disabled for its delay, Esc declines, no default).
  - **Approval (mockup screen 8):** heading StyleHeading, the note muted, the script in the read-only edit box with StyleMono on Surface colour inside a `CardSurface`; Decline Secondary, Approve Secondary (consent rule).
  - **Feed window:** StyleMono list in the owner-drawn list, buttons Secondary, the window background from the palette.
- [ ] **Step 1: Write failing tests:**
  - `TestApprovalNoOverlap`: a 70-line script and a 300-character note at 96 and 192 DPI → `Overlaps` empty.
  - `TestApprovalKinds`: both buttons Secondary, none default.
  - `TestFeedNoOverlap`: at 96 and 192 DPI, `Overlaps` is empty.
- [ ] **Step 2: Run** `go test ./internal/supporter`. Expected: the new tests FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Add the `uishots` test** `TestShotsSupporter` (approval, feed; matrix as in Task 9; files `supporter-<state>-<palette>-<dpi>.png`).
- [ ] **Step 5: Run** `go test ./internal/supporter` and the shots. Expected: PASS.
- [ ] **Step 6: Commit** `feat(supporter): modern look for the approval and feed windows`

### Task 12: Screenshots, docs and the size check

**Files:**
- Create: `docs/superpowers/ui-screenshots/` (PNGs), `scripts/shots.ps1`
- Modify: `README.md`, `docs/superpowers/2026-11-20-m1-followups.md`

**Interfaces:**
- Consumes: everything above.
- [ ] **Step 1: Write** `scripts/shots.ps1`. It sets `RH_SHOTS_DIR` to `docs\superpowers\ui-screenshots`, clears the PNGs there, and runs `go test -tags uishots -count=1 -run TestShots ./internal/helper ./internal/agent ./internal/supporter`.
- [ ] **Step 2: Run it.** Expected: PNGs for every state × {light, dark, hc} × {96, 192}.
- [ ] **Step 3: Update `README.md`:**
  - The client receives `RemoteHelp.exe` (built with `REMOTEHELP_RELAY`) and double-clicks it: the start screen, then Get help now or Install.
  - Installing: the wizard.
  - Uninstalling: Apps & features → the wizard.
  - Smoke tests:
    - replace the install-link steps with the start screen and wizard steps (UAC appears only after a click; cancel UAC once and see the notice);
    - check light, dark and high contrast once each;
    - add a Narrator pass over the start screen and the code window (every button and check box is announced by name);
    - the icon in Explorer, the taskbar, the tray (idle and connected), the Start menu and Apps & features;
    - UAC shows "RemoteHelp" as the program name, with "Unknown publisher" until M4.
  - Remove the `.cmd` launcher advice. For a test build with no relay built in, use `--relay`.
- [ ] **Step 4: Update the follow-ups doc** with a section "Modern UI follow-ups":
  - the new texts awaiting sign-off (every key from Tasks 4 and 7, both languages);
  - code signing (M4) for the publisher name;
  - anything the reviews parked.
- [ ] **Step 5: Verify:**
  - `go vet ./...`, `$env:GOOS="linux"; go vet ./...; Remove-Item Env:GOOS`, `go test -count=1 ./...`;
  - `.\scripts\build.ps1 -Version 1.0.0`;
  - `bin\helper.exe` ≤ 12 MB;
  - `git diff --stat HEAD~12 -- go.mod go.sum` shows no change.

  Expected: all clean; size printed.
- [ ] **Step 6: Commit** `docs: screenshots of the new look; README and follow-ups for the installer`
