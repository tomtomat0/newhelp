# AI-first remote support for Windows — design

Date: 2026-11-20 · Status: awaiting owner approval · Working name: **RemoteHelp** (placeholder)

## 1. Intent and why

Tech supporters help people who are not good with computers. Today's tools (TeamViewer, Quick Assist, RustDesk, MeshCentral) are built around a human clicking around a remote desktop. The owner wants a tool built around a different way of working:

- **An AI agent does the hands-on work** (diagnosing, running commands, fixing). It is faster and cheaper than a human.
- **The human supporter oversees**: gives the agent instructions, watches, approves, steps in.
- **The person being helped does almost nothing**: start a small program, read out a code, click Allow.
- It works **over the internet**, connects **quickly**, and is **lightweight and easy to install** compared to TeamViewer and similar tools.

Why now: no existing program works this way.

Origin: a real session (2026-11-20) where an AI agent fixed a laptop's missing microphone over SSH. The fix took minutes; *getting connected* took most of the session (no password available, keys had to be pasted via a makeshift web page, same-network only). See §10 for lessons that shape this design.

## 2. People and roles

| Role | What they do |
|---|---|
| **Person being helped** ("helpee") | Runs the helper app, reads a code to the supporter, clicks Allow. Can see that someone is connected, toggle screen view, and end the session at any time. |
| **Supporter** | Installs the supporter tool once. Talks to their own AI agent (e.g. Claude Code), approves changes in Supervised mode, watches activity. May run several sessions at once. |
| **AI agent** | Brought by the supporter (not part of this product). Uses the supporter tool to connect, investigate and fix. |

## 3. Goals, non-goals, anti-goals

**Goals (v1)**
- Connect a supporter's AI agent to a helpee's Windows PC over the internet in under a minute, with the helpee doing at most: download/run, click Yes on one admin prompt, read a code, click Allow.
- Give the agent the tools it needs to support: run PowerShell (as admin), read/write files, take screenshots (when allowed), gather system info.
- Two modes: **Supervised** (changes wait for the supporter's approval) and **Auto** (agent acts, supporter watches and can stop it).
- **Optional permanent access**: the helpee can allow the supporter to reconnect later without being present.
- **Optional normal installation** of the helper app (Start menu entry, uninstall entry, auto-start), in addition to run-without-installing.
- A relay the owner hosts; the same relay can be self-hosted.
- Work with Claude Code out of the box, and with other agents that speak the same standard (MCP).

**Non-goals (v1)**
- No AI built into the product; no model choice, no AI billing.
- No full remote control (mouse/keyboard) — screenshots only. Designed so it can be added later.
- Helped side: Windows 10 (1809+) and 11 only. No macOS/Linux/mobile helpee.
- No team/organisation management, billing or ticketing.

**Anti-goals (would make it a failure even if it works)**
- The helpee has to type commands, copy keys, know an IP address, or change router/firewall settings.
- The helpee cannot tell that someone is connected, or cannot stop it.
- The AI agent can approve its own changes in Supervised mode.
- A heavyweight install (big installer, drivers, reboots, always-on services when not wanted).
- A tool that is easy for scammers to abuse (silent access, hidden permanent access).

## 4. Constraints

- Helpee PCs are behind home routers/NAT; no inbound connections. Everything goes outbound to the relay over **HTTPS/WebSocket on port 443** so it passes typical firewalls and proxies.
- Many fixes need admin rights (today's fix reset a driver). Commands must be able to run elevated.
- Windows runs SSH/services in a separate session (session 0) that cannot see the user's desktop. Screenshots and anything that touches the visible desktop must run inside the logged-in user's session.
- Windows is localised (today's laptop was German): tools must not depend on parsing English command output.
- Unsigned downloaded programs trigger SmartScreen ("Windows protected your PC"). See §9, open question 1.

## 5. Approaches considered

| | Approach | Trade-off | Verdict |
|---|---|---|---|
| A | Extend MeshCentral or RustDesk with an AI-agent layer | Relay, terminal, screen sharing, service already proven. But large codebases built around a human clicking; hard to make lightweight and AI-first; RustDesk is AGPL. | Rejected |
| B | Enable Windows' built-in OpenSSH server and tunnel it through the relay | Least code; Claude Code already speaks SSH. But a raw shell cannot enforce Supervised mode; enabling OpenSSH sometimes fails/takes minutes (on-demand download); screenshots still need a separate component. | Rejected |
| **C** | **Build small from scratch: one helper program, a relay, a supporter tool** | More to build up front; connection security is ours to get right. But the product controls everything that runs, so modes, consent, screen toggle are enforced on the helped PC and cannot be bypassed; as lightweight as possible. | **Chosen** (owner), with the addition that the helper can also be **installed like a normal app** |

## 6. Decisions made by the owner

1. Users are tech supporters; the human oversees, the AI agent does the work.
2. Two modes: **Auto**, and **Supervised** ("like today": investigate freely, changes wait for approval).
3. The agent can see the screen **only if that is enabled**.
4. **Bring your own agent**: the product is the connection + tools; Claude Code (or similar) finds and uses it.
5. Relay: **hosted by the owner, and self-hostable** with the same program.
6. **Optional permanent access** for later reconnects.
7. **Approach C**, plus an option to **install the helper permanently like a normal app**.
8. Visible "someone is connected" indicator and one-click end for the helpee (proposed, accepted).

## 7. Design

### 7.1 Components

```
 Helpee PC                          Internet                 Supporter PC
┌──────────────────────┐                                   ┌───────────────────────────┐
│ helper.exe (user UI) │◄─┐      ┌──────────────┐      ┌──►│ supporter tool            │
│  code, Allow, End,   │  │ WSS  │    Relay     │ WSS  │   │  - MCP server (for agent) │
│  screen toggle,      │  ├─────►│ pairing codes│◄─────┤   │  - approval prompt (human)│
│  activity log        │  │ 443  │ routes bytes │ 443  │   │  - CLI                    │
│ elevated worker      │──┘      └──────────────┘      │   └─────────────▲─────────────┘
│  (runs commands)     │                               │                 │ MCP (stdio)
│ [optional service    │                               │          ┌──────┴──────┐
│  for permanent mode] │                               │          │ Claude Code │
└──────────────────────┘                               │          └─────────────┘
```

All three are written in **Go** (single static binaries, no runtime needed).

### 7.2 Helper app (helpee side)

One program, `helper.exe`, target size ≈10 MB.

- **Run without installing** (default): download from a short URL, run, click Yes on the admin prompt (UAC), see a 6-digit code. Closing the window ends access completely; nothing is left running.
- **Install like a normal app** (optional, offered on first run or via `/install`): copies itself to Program Files, Start menu entry, entry in "Apps & features" with a working uninstall, optional start with Windows. Installing alone does **not** grant permanent access.
- **Window contents** (sketch):
  ```
  ┌ RemoteHelp ───────────────────────────────┐
  │  Your code:   482 913                     │
  │  Read this code to your supporter.        │
  │                                           │
  │  ● Connected: Tom (Supervised mode)       │
  │  [✓] Allow screen view                    │
  │  Last action: Checked sound devices       │
  │                                           │
  │  [ End session ]        [ Show activity ] │
  └───────────────────────────────────────────┘
  ```
- When a supporter connects with the code, the helpee sees **"Tom wants to connect — Allow / Deny"**. (Builder may make the wording friendlier; the explicit Allow stays.)
- A small always-visible indicator (tray icon + coloured border or banner) while connected.
- **Activity log** in plain language, readable by the helpee, kept locally.
- **Screen view toggle**: off by default; the helpee switches it on (the supporter/agent can *ask* via a prompt the helpee answers). Screenshots are captured by the user-session part of the helper, never by the elevated/service part.
- **Elevated worker**: after the single UAC prompt, commands run with admin rights. In run-once mode it is a child process of the helper; it exits with it.

### 7.3 Permanent access (optional)

- Offered only during a live session, requested by the supporter, accepted by the helpee in a clear dialog: "Let Tom connect to this PC later, even when you're not here?"
- Accepting installs the helper (if not installed) plus a **Windows service** (runs commands, keeps an outbound connection to the relay) and a **user-session component** started at login (indicator, screen view, Allow prompts).
- Pairing is pinned: the helpee's PC stores the supporter's public key; only that supporter can reconnect.
- The helpee can revoke at any time from the app, the Start menu, or by uninstalling. Uninstall removes service and keys.
- While a supporter is connected in permanent mode, the indicator still shows when someone is logged in at the PC.

### 7.4 Relay

- Single Go binary (also a Docker image) for self-hosting; the owner runs the hosted instance.
- Responsibilities: hand out short-lived pairing codes, match a supporter to a helper, forward an **end-to-end encrypted** stream between them, keep persistent helpers reachable.
- The relay **cannot read session content**: helper and supporter tool set up their own encryption over the relay connection (keys exchanged during pairing; the code alone must not be enough for the relay to read traffic).
- **Supporter accounts** on the hosted relay so strangers cannot use it (sign-up flow and limits: see §9). A self-hosted relay uses a simple shared secret or its own account list.
- Codes: 6 digits, expire after ~10 minutes or first use, rate-limited against guessing.

### 7.5 Supporter tool

- One program, `supporter` (Windows first; Go makes macOS/Linux builds cheap — builder's call whether to ship them in v1).
- **MCP server** (stdio) that Claude Code finds after one setup command (e.g. `claude mcp add remotehelp -- supporter mcp`). Tools offered to the agent (names indicative):
  - `connect(code)` / `list_sessions` / `end_session`
  - `run_powershell(session, script, timeout)` → stdout, stderr, exit code (runs elevated on the helpee PC)
  - `read_file`, `write_file`, `list_dir`
  - `screenshot(session)` → image, or a clear "screen view is off" error
  - `system_info(session)` → structured OS/hardware/driver/device summary (locale-independent)
  - `request_screen_view`, `request_permanent_access` → prompt shown to the helpee
  - `set_mode` is **not** an agent tool; only the human changes modes.
- **Supervised mode — approvals**: every command that may change the PC requires approval from the human, given **outside the agent's reach** (a prompt in the supporter tool's own window/terminal, not an MCP tool). The helper PC refuses unapproved change-commands, so approval is verified end-to-end, not just client-side (e.g. approvals are signed with a key the agent process cannot use — builder designs the mechanism).
  - What counts as "may change the PC": builder decides; a sound default is "everything except an allowlist of read-only commands/cmdlets", with the approval prompt showing the exact script.
- **Auto mode**: no approvals; the human sees a live feed of commands and can stop the agent or end the session instantly.
- **CLI** for humans: `supporter connect 482913`, `supporter sessions`, `supporter shell <session>` (interactive PowerShell), `supporter mode <session> auto|supervised`.

### 7.6 Connection flow (one-time session)

1. Supporter sends the helpee a short link (or reads it out on the phone).
2. Helpee downloads and runs `helper.exe`, clicks **Yes** (admin prompt), sees a code, reads it out.
3. Supporter tells their agent "connect to 482 913" (or runs `supporter connect`).
4. Helpee sees "Tom wants to connect — Allow?" and clicks **Allow**. Session starts in **Supervised** mode unless the supporter's default says otherwise.
5. Agent works; helpee sees indicator + plain-language activity; supporter approves changes (Supervised) or watches (Auto).
6. Either side ends the session; in run-once mode the helper exits and nothing remains.

## 8. Security essentials (v1)

- TLS to the relay + end-to-end encryption helper↔supporter; relay sees only metadata.
- Explicit helpee consent for: the session, screen view, permanent access. All visible and revocable.
- Audit log on the helpee PC (plain language) and on the supporter side (exact commands + approvals).
- Session time limit for one-time sessions (builder picks, e.g. 8 h) and idle timeout.
- No hidden mode: the helper never runs without an indicator while a supporter is connected.
- Updates: signed update mechanism for installed helpers/services (builder designs).

## 9. Release decisions (owner, 2026-11-20)

1. **Code signing: unsigned or self-signed at first.** Helpees will see SmartScreen's "Windows protected your PC" (More info → Run anyway); a self-signed certificate does not remove that warning, it only fills in the publisher name for people who trust the certificate. The build must have a signing step that is a no-op/self-signed today and can switch to a real certificate (e.g. Azure Trusted Signing or a purchased certificate) later without code changes. The helper's first-run text and the supporter's download instructions should prepare the helpee for the warning.
2. **Hosted relay: invite-only to start.** The owner creates supporter accounts (CLI or admin command on the relay); no public sign-up, no payments, no usage tiers in v1. Keep accounts in a form that allows adding sign-up later.
3. **Languages: German and English** for everything the helpee sees, picked automatically from the Windows display language (fallback English). Supporter tool and agent-facing tool descriptions: English only.

Builder's calls already made in this document: sessions start in Supervised mode; 6-digit codes expiring after ~10 min; helpee must click Allow even after reading the code; screen view off by default; supporter tool Windows-first.

## 10. Lessons from the 2026-11-20 session (for the builder)

- Pairing without the helpee's password was the hardest part; this design removes keys/passwords from the helpee's view entirely.
- Commands run in session 0 cannot see the desktop, the console user's per-user settings (HKCU) must be reached explicitly, and screenshots need the user session — hence the split between user-session helper and elevated worker/service.
- Output was German; `powercfg` and other tool output differed from English. The `system_info` tool and any built-in helpers should use APIs/registry, not text parsing.
- Audio-device diagnosis needed Core Audio COM calls and PnP/registry queries; good candidates for built-in read-only helper commands later.

## 11. Left to the builder

Protocol and encryption details; exact MCP tool names and schemas; how approvals are made tamper-proof; UI toolkit for the helper window (must stay small); relay storage (likely none beyond accounts/persistent pairings); update mechanism; logging format; test strategy (including a fake helper for relay/supporter tests); whether supporter builds for macOS/Linux ship in v1.
