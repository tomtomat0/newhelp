# RemoteHelp: modern look and one-file installer (design)

Date: 2026-11-29. Status: approved by the owner's instruction "choose the best one automatically and continue without asking me"; every choice below that the owner did not make is marked **Ruling**.

Mockups: `docs/superpowers/ui-mockups/light-all-screens.html` (the chosen direction, every screen) and `visual-direction.html` (the three directions considered). They are drawn at real window size with only what Windows can paint natively.

## Why

The owner stopped the M3a smoke test because RemoteHelp does not feel professional:

- "the ui should be clean like googles, githubs, claudes or discords";
- "the installer step should be cleaner (not just a bat, but an exe. and it should feel professional)".

Clients are non-technical people who must trust a program that gives someone else administrator access to their PC. A dated look and a bare install step erode that trust before any help happens. The .bat seen in the test was only a test launcher (that build had no relay address built in), but the real install step is still a link in the help window followed by a plain message box, with no icon, no progress and no branding.

## Owner decisions

- **One file** (owner, 2026-11-26): a single exe. It opens on a start screen with "Get help now" and "Install on this PC", rather than shipping a separate setup program.
- **Choose automatically and continue without asking** (owner, 2026-11-29).

## Goals

1. Every RemoteHelp window looks like a current, clean app: flat surfaces, generous spacing, one accent colour, rounded corners, a clear type scale and a real app icon.
2. Starting the file shows a RemoteHelp screen **before** any Windows prompt. Administrator rights are requested only when the client clicks a choice.
3. Installing is a short, real setup flow in its own window: confirm → progress with the real steps → done, with "Open RemoteHelp". Uninstalling gets the same treatment.
4. No Windows message box is left anywhere a client or supporter can see it; one styled dialog replaces them all.
5. The exe carries an icon and version information, so Explorer, the UAC prompt ("Program name: RemoteHelp"), the taskbar, the tray, the Start menu and Apps & features all show RemoteHelp properly.

## Non-goals

- **Code signing.** "Unknown publisher" in UAC and SmartScreen stays until M4 (needs a paid certificate). This is the largest remaining unprofessional signal; the done report must say so.
- **Wording changes.** Existing texts and i18n keys stay exactly as they are (sign-off pending, honest-wording rules from the M3 spec). New screens get new keys in German and English.
- **Behaviour changes** to sessions, permissions, consent rules or security checks. Everything the M1–M3 specs require still holds and is still tested.
- **Tray menu.** It stays the native Windows menu; only the tray icon changes.
- **A separate setup program, an MSI, or an installer framework.**

## Anti-goals (failures even if it works)

- A consent question that nudges: Allow coloured as the primary action, a default button, or Enter accepting. Consent buttons stay visually equal, with no default; Esc declines; Allow is greyed for about 2 s, and that greyed state must be clearly visible.
- Supporter-supplied text (notes, reasons, names) rendered as anything but plain text.
- A UI that breaks keyboard use, screen readers, high contrast or 200 % scaling, which the current native controls handle.
- A fake progress bar.
- `helper.exe` above 12 MB, a new Go module, or cgo.

## Constraints (unchanged from the main and M3 specs)

- Windows 10 1809+ and Windows 11. Go, no cgo, no new Go modules unless unavoidable and justified. `helper.exe` ≤ 12 MB (8.4 MB today).
- German and English for everything the client sees.
- The same exe runs as the elevated one-time helper, the LocalSystem service, the per-user session part (`agent`, **not** elevated) and the install/uninstall roles.

## Approaches considered

1. **Paint our own look on the existing native windows (chosen).** Keep `internal/winui` and real Win32 child windows (buttons, check boxes, list box, edit boxes) for focus, tab order, keyboard, accessibility and the existing tests. Paint them ourselves: comctl32 v6 custom draw / owner draw for buttons and check boxes, an owner-drawn list box, GDI+ (flat C API in `gdiplus.dll` via syscall) for anti-aliased rounded shapes, GDI with ClearType for text, DWM attributes for the Windows 11 frame. No new modules, tiny size cost, works everywhere the program runs today.
2. **Web UI in WebView2 (rejected).** Looks the most like a web app with the least drawing code, but: the UI runs in an elevated process and shows supporter-supplied text, so HTML becomes a new injection surface; the runtime is not guaranteed on Windows 10 1809; a single exe cannot rely on `WebView2Loader.dll`, so it needs a new module or a large hand-written COM layer; and a missing runtime would need the old UI as a fallback, i.e. two UIs.
3. **Restyle only colours and fonts of stock controls (rejected).** Cheap, but stock buttons, check boxes and list boxes keep their 2005 look. It would not meet goal 1.

**Ruling:** approach 1. Cost if wrong: a later switch to a web UI would replace most of this work.

## Visual design

**Ruling: direction A, "Light"** (white surfaces, thin grey borders, one blue accent; closest to Google and GitHub), following the Windows app theme: the same layout in a dark palette when Windows apps are set to dark (`AppsUseLightTheme` = 0), and system colours when high contrast is on. Considered: B "Warm" (paper white, terracotta) and C "Dark" (Discord-like; harder to read for older clients). Cost if wrong: one palette file.

Tokens (light / dark):

| Token | Light | Dark |
|---|---|---|
| background | #FFFFFF | #1F1F1F |
| surface (cards, code box) | #F6F8FA | #2A2A2A |
| accent surface (question card) | #F3F8FE | #1C2B3F |
| border | #D0D7DE | #3D3D3D |
| divider | #EAEEF2 | #333333 |
| text | #1F2328 | #F0F0F0 |
| muted text | #57606A | #A8A8A8 |
| accent | #1A73E8 | #4C8DF6 |
| text on accent | #FFFFFF | #FFFFFF |
| success | #1A7F37 (pill bg #DAFBE1, text #116329) | #3FB950 (pill bg #12361F, text #7EE2A8) |
| danger | #CF222E | #F85149 |
| disabled text / border | #8C959F / #E1E4E8 | #6E6E6E / #333333 |

High contrast: all tokens map to system colours (`COLOR_WINDOW`, `COLOR_WINDOWTEXT`, `COLOR_HIGHLIGHT`, `COLOR_HIGHLIGHTTEXT`, `COLOR_GRAYTEXT`, `COLOR_BTNFACE`), no fills other than those, and every control keeps a visible border.

Type: "Segoe UI Variable Display" for titles and the code, "Segoe UI Variable Text" for the rest when installed (Windows 11), otherwise "Segoe UI". Sizes in DIPs: title 22 semibold, heading 16 semibold, body 14, small 12, code 40 semibold with wide letter spacing (drawn as two groups of four digits).

Shapes: radius 8 for windows' cards, choices and the code box; 6 for buttons; check boxes radius 4; pill fully rounded. 1 px borders (scaled with DPI). No shadows, blur or gradients.

Buttons: **primary** (accent fill, white text), **secondary** (surface fill, border), **danger** (background fill, danger text and border). Hover darkens by about 6 %, pressed by about 12 %. Disabled: disabled text and border on surface, clearly different from enabled. Keyboard focus: a 2 px accent ring outside the shape, shown whenever the control has focus via keyboard (follows `WM_UPDATEUISTATE`). Consent questions use two **secondary** buttons.

Window frame: standard caption with the RemoteHelp icon. On Windows 11, rounded corners (`DWMWA_WINDOW_CORNER_PREFERENCE`), dark caption in dark mode (`DWMWA_USE_IMMERSIVE_DARK_MODE`) and caption colour = background (`DWMWA_CAPTION_COLOR`); on Windows 10 the attributes that fail are simply skipped.

## Screens

Every screen is in the mockup; numbers refer to it.

1. **Start screen** (new). Heading "RemoteHelp", subtitle "Was möchten Sie tun?" / "What would you like to do?". Two choice cards: "Jetzt Hilfe bekommen" ("Ihr Helfer verbindet sich einmalig mit diesem PC.") and "Auf diesem PC installieren" ("Für dauerhafte Betreuung."). The mockup's "Hilfe von Tom" cannot be shown here: the supporter's name is only known after the code is used. Choice cards are buttons (keyboard and screen-reader reachable); the first has focus but is not a default button. Footer: version. Shown by the **non-elevated** process.
   - "Get help now" → relaunch elevated as today (`RelaunchElevated` with the original args plus an internal flag that skips the start screen); the new window opens at the same position; this window closes once the elevated copy has started. UAC cancelled → the start screen stays and shows the existing `admin_needed` + `admin_retry` text inline.
   - "Install on this PC" → the install flow (screen 2) in the same window.
   - Hidden install choice when this exe **is** the installed copy (same check as `installer()` today). **Ruling:** the start screen is still shown with the single "Get help now" choice, so every start shows RemoteHelp before UAC. Cost if wrong: one extra click for Start-menu starts.
   - `--no-admin` and `--console` skip the start screen (testing paths, unchanged).
2. **Install** (replaces the install link and its message box). 2a confirm page: what happens, the target folder, Cancel / Install (primary, with the UAC shield via `BCM_SETSHIELD`). Clicking relaunches elevated as `install --wizard` with the relay and language; the elevated copy opens the same window at the same position on 2b, and the first window closes. 2b progress: the real install steps as a checklist, each ticked when `install.Install` reports it done (the install package reports progress through a callback). 2c done: "RemoteHelp ist installiert", Close / Open RemoteHelp (starts the installed copy from Program Files, unelevated, which shows its start screen). Failure: the same page with a danger heading, the existing `install_failed` text and "Try again". The window cannot be closed during 2b.
   - The in-window install link in the code window goes away; installing is reached from the start screen. `helper.exe install` without `--wizard` keeps working for scripts.
3. **Code screen.** Title "Ihr Code" style heading using the existing code-screen texts, the code in the code box, a status line with a dot, Close as a secondary button.
4. **Connected** (helper window). Status pill with the existing connected/mode texts, question card above the activity list when a question is open, owner-drawn activity list (time column in muted text, row dividers), screen-view check box, "End session" as a danger button. Existing texts only.
5. **Permanent-access question.** Same question card, existing texts, check box, two secondary buttons, no default.
6. **Missed-session summary.** Heading, the existing summary text, the list, OK (primary).
7. **Dialog** (replaces every `MessageBox`). A small modal window: optional heading, body text (plain, wrapping), up to three buttons (primary/secondary/danger), an info/warning/error accent shown as a coloured bar or glyph next to the heading. `winui.Dialog` returns which button was pressed; Esc and the close box return the cancel/decline result, as with message boxes today. Used for the 23 `MessageBox` calls, the session part's End confirmation (End only / Turn off access / Cancel) and turn-off confirmation.
8. **Supporter windows** (`approvaldlg`, `feedwin`). **Ruling:** in scope; they share `winui`, so they get the same look for little cost. Script text stays in a read-only monospace edit box (Consolas) on the surface colour.
9. **Session banner.** A white (dark: background) bar with a bottom border and rounded bottom corners on Windows 11, success dot + "Tom ist verbunden" (existing text), mode in muted text, screen-view check box, End session (danger). Still topmost, same size rules.
10. **Activity prompt, fallback tray texts, turn-off result** in the session part: same dialog and card styles.
11. **Uninstall** (Apps & features → `helper.exe uninstall`): the same wizard window: confirm (existing uninstall question text) → progress (real steps) → done (existing `uninstalled` text). The elevated handoff and the `finish-uninstall` copy in ProgramData stay as they are.

## App icon and exe resources

- **Icon** (**Ruling**: an accent-blue rounded square with a white glyph built only from circles, rings and arcs: a ring with a short "signal" arc, no letters, so no font is needed). Generated by a Go program with a small supersampling rasterizer (standard library only; no image assets checked in as the source of truth), at 16, 20, 24, 32, 40, 48, 64 and 256 px, PNG-compressed for 256. A connected variant (green dot in the corner) for the tray while someone is connected, replacing today's `IDI_INFORMATION` / `IDI_APPLICATION` tray icons.
- **Resource file**: a small Go tool in the repo (`cmd/mkwinres` or `internal/tools/...`, standard library only) writes `cmd/helper/rsrc_windows_amd64.syso` at build time with the icon group (ID 1), the connected icon, and a version resource (CompanyName "RemoteHelp", FileDescription "RemoteHelp", ProductName "RemoteHelp", FileVersion/ProductVersion from `build.ps1 -Version`, OriginalFilename "helper.exe"). The `.syso` is generated, not committed (git-ignored), so the version is always right; the Linux relay build ignores it by name. **No application manifest is added** (visual styles keep coming from today's activation-context code; DPI awareness stays in `InitDPI`), because the same exe must start unelevated as `agent`.
- `supporter.exe` gets the same icon and a version resource with FileDescription "RemoteHelp Supporter".
- Windows and dialogs load the icon from the module (`LoadImageW` with the exe's instance, right size for the DPI); the tray uses the small icon at the tray DPI.

## Apps & features entry

Already complete: `SetUninstallEntry` writes `DisplayIcon`, `Publisher`, `InstallLocation`, `EstimatedSize`, `NoModify` and `NoRepair`. Once the exe carries the icon, Apps & features shows it. No change needed.

## Distribution file name

**Ruling:** `build.ps1` also writes `bin\RemoteHelp.exe` (same bytes as `bin\helper.exe`) as the file clients download. Install still copies to `Program Files\RemoteHelp\helper.exe`, and update releases keep `helper.exe`, so M3b is untouched. Cost if wrong: one copy line.

## Testing

- All existing tests keep passing; behaviour tests (no default button, Esc declines, Allow greyed ~2 s, topmost banner, plain-text rendering) are unchanged. Layout numbers may change.
- New unit tests: palette selection (light / dark / high contrast from fake registry/system values), the .ico and .syso writers (parse back what they wrote: icon directory, resource directory, version strings), the dialog's result mapping (buttons, Esc, close box), the install progress callback order, the start screen's choices (install hidden for the installed copy; UAC cancelled keeps the screen with the message), and the Apps & features values.
- Painting is checked by screenshots, not unit tests: a screenshot harness renders every screen in light, dark and high contrast at 100 % and 150 % into `docs/superpowers/ui-screenshots/`. The final review compares them with the mockup.

## Settled after the builder check (all **Rulings**)

1. **Uninstall flow and processes.** Today `uninstall` has no confirmation. New: the unelevated `uninstall` (Apps & features starts it unelevated) shows the confirm page (new text) with Cancel / Uninstall (danger, UAC shield). Uninstall relaunches elevated as `uninstall --wizard` at the same window position. That process shows the progress checklist: service removed, permanent access off and the relay told, Start menu entries removed, Apps & features entry removed. Then it shows the done page with the existing `uninstalled` text, and the program folder goes when that window closes. `finish-uninstall` still waits for that process to exit. It shows nothing on success and the styled dialog on failure. Cost if wrong: the done page appears a moment before the folder is gone.
2. **Start screen and arguments.** Flag parsing, language detection and the no-relay check run before the start screen, as they run before elevation today. "Get help now" relaunches with `os.Args[1:]` plus the internal skip flag. `--no-admin` and `--console` behave exactly as today and never show the start screen. The Start menu entry runs the one-time helper (not `agent`), so "Get help now" there also elevates.
3. **Install steps.** A fixed list of three steps with new text keys: copy the program, create the Start menu entry, register in Apps & features. `install.Install` gains a progress callback (`func(step int)`, called after each step). A step that had nothing to do (reinstall) is still ticked. "Try again" re-runs the whole `install.Install`, which must be safe to repeat; a test proves it.
4. **Dialog threading.** `winui.Dialog` blocks like `MessageBox`. It may be called from any goroutine, before or without a main window, in every role except the service (which shows nothing). It locks its OS thread and runs its own window and message loop. With an owner, it disables the owner while open and centres on it; without one, it centres on the screen and is topmost.
5. **"Open RemoteHelp" after installing** starts the installed copy as the signed-in user, not as the administrator who answered UAC. It uses the shell's token: `GetShellWindow` → its process → `OpenProcessToken` → `DuplicateTokenEx` → `CreateProcessWithTokenW`. If that fails, the window just closes; the done page already says where to find RemoteHelp.
6. **Accessibility baseline.** Every control stays a real child window with its text set: button and check-box roles, names, tab order and keyboard handling stay native. Check boxes are painted through comctl32 custom draw, so their state stays native. Owner-drawn list rows keep their text in the list box. A test asserts names and tab order for each screen. A Narrator pass is added to the README smoke test.
7. **Screenshot matrix:** light, dark and high contrast at 100 % and 200 % (the harness overrides the window DPI), including the supporter windows.
8. **Size cap** applies to `bin\helper.exe` from `build.ps1`, including the resources.
9. **Supporter windows** use the same palettes as the client windows (light, dark, high contrast).
10. **New texts** are drafted in German and English by the builder and listed for the owner's sign-off in the follow-ups doc.

## Left to the builder

Exact pixel layout of each screen within the mockup's spirit; how hover tracking is done; whether the activity list is a list box or a list view (owner-drawn either way, keeping keyboard scrolling and accessibility); the spinner (a static ring segment advanced by a timer is enough); the internal flag name for "skip the start screen"; how the installed-copy start from "Open RemoteHelp" is launched unelevated from an elevated process (e.g. via the shell's `explorer.exe` handoff or the window station's linked token).

## Owner to-dos created by this work

- Sign off the new German and English texts (start screen, install/uninstall wizard, dialog headings), listed in the follow-ups doc.
- Code signing (M4) for the publisher name.
