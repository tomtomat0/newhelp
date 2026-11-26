// Package mcpserver exposes the supporter's sessions as MCP tools for an AI
// agent. The tool descriptions are what the agent reads.
package mcpserver

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"time"
	"unicode/utf16"
	"unicode/utf8"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/secure"
	"github.com/tomtomat0/newhelp/internal/supporter"
	"github.com/tomtomat0/newhelp/internal/version"
)

const (
	defaultTimeout = 120 * time.Second
	maxTimeout     = 3600 * time.Second
	// defaultReadBytes is how much read_file returns when the agent gives no
	// max_bytes: enough for most text files, small enough not to fill the
	// agent's context by accident. It may ask for up to 1 MiB.
	defaultReadBytes = 64 << 10
)

// clampTimeout turns the agent's timeout_sec into a duration: 120 s if unset,
// at most one hour.
func clampTimeout(sec int) time.Duration {
	switch {
	case sec <= 0:
		return defaultTimeout
	case time.Duration(sec) > maxTimeout/time.Second:
		return maxTimeout
	}
	return time.Duration(sec) * time.Second
}

type connectIn struct {
	Code string `json:"code" jsonschema:"the 8-digit code the helpee read out, or the name or ID of a PC with permanent access (see list_devices)"`
}

type consoleUserOut struct {
	Name    string `json:"name"`
	SID     string `json:"sid"`
	Profile string `json:"profile"`
}

type connectOut struct {
	Session   string `json:"session"`
	Computer  string `json:"computer"`
	User      string `json:"user"`
	OSVersion string `json:"os_version"`
	Lang      string `json:"lang"`
	Mode      string `json:"mode"`
	// Permanent sessions only.
	Permanent   bool            `json:"permanent"`
	ConsoleUser *consoleUserOut `json:"console_user,omitempty"`
	Locked      bool            `json:"locked"`
	IdleSec     int64           `json:"idle_sec"`
	ScreenAway  bool            `json:"screen_away"`
	// Version is the helper's version, "" if unknown; Caps are the
	// capabilities it has (see helperCaps).
	Version string   `json:"version"`
	Caps    []string `json:"caps"`
}

type permanentIn struct {
	Session string `json:"session" jsonschema:"session ID from connect, such as s1"`
	PCName  string `json:"pc_name" jsonschema:"your label for the PC, such as Müller office (at most 40 characters, unique)"`
	Note    string `json:"note,omitempty" jsonschema:"optional; a few plain words in the helpee's language (see connect's lang) shown to the helpee"`
}

type permanentOut struct {
	ID         string `json:"id"`
	Name       string `json:"name"`
	ScreenAway bool   `json:"screen_away"`
}

type deviceOut struct {
	ID         string    `json:"id"`
	Name       string    `json:"name"`
	Online     bool      `json:"online"`
	LastSeen   time.Time `json:"last_seen,omitzero"`
	Registered bool      `json:"registered"`
	RelayOnly  bool      `json:"relay_only,omitempty"`
}

type devicesOut struct {
	Devices []deviceOut `json:"devices"`
}

type listIn struct{}

type sessionOut struct {
	ID       string    `json:"id"`
	Computer string    `json:"computer"`
	User     string    `json:"user"`
	Mode     string    `json:"mode"`
	Started  time.Time `json:"started"`
}

type listOut struct {
	Sessions []sessionOut `json:"sessions"`
}

type runIn struct {
	Session    string `json:"session" jsonschema:"session ID from connect, such as s1"`
	Script     string `json:"script" jsonschema:"the PowerShell script"`
	TimeoutSec int    `json:"timeout_sec,omitempty" jsonschema:"timeout in seconds (default 120, at most 3600)"`
	Note       string `json:"note,omitempty" jsonschema:"optional; a few plain words in the helpee's language (see connect's lang) shown in the helpee's activity list"`
}

type runOut struct {
	Stdout     string `json:"stdout"`
	Stderr     string `json:"stderr"`
	ExitCode   int    `json:"exit_code"`
	Truncated  bool   `json:"truncated"`
	TimedOut   bool   `json:"timed_out"`
	DurationMs int64  `json:"duration_ms"`
}

type readFileIn struct {
	Session  string `json:"session" jsonschema:"session ID from connect, such as s1"`
	Path     string `json:"path" jsonschema:"absolute local path of the file, such as C:\\Windows\\win.ini"`
	Offset   int64  `json:"offset,omitempty" jsonschema:"byte offset to start reading at (default 0)"`
	MaxBytes int    `json:"max_bytes,omitempty" jsonschema:"most bytes to return (default 65536, at most 1048576)"`
	Note     string `json:"note,omitempty" jsonschema:"optional; a few plain words in the helpee's language (see connect's lang) shown in the helpee's activity list"`
}

type readFileOut struct {
	Path     string `json:"path"`
	Size     int64  `json:"size"`
	Offset   int64  `json:"offset"`
	Bytes    int    `json:"bytes"`
	EOF      bool   `json:"eof"`
	Encoding string `json:"encoding"`
	Content  string `json:"content"`
}

type listDirIn struct {
	Session string `json:"session" jsonschema:"session ID from connect, such as s1"`
	Path    string `json:"path" jsonschema:"absolute local path of the folder, such as C:\\Users"`
	Note    string `json:"note,omitempty" jsonschema:"optional; a few plain words in the helpee's language (see connect's lang) shown in the helpee's activity list"`
}

type entryOut struct {
	Name     string    `json:"name"`
	Dir      bool      `json:"dir"`
	Size     int64     `json:"size"`
	Modified time.Time `json:"modified"`
}

type listDirOut struct {
	Path      string     `json:"path"`
	Entries   []entryOut `json:"entries"`
	Truncated bool       `json:"truncated"`
}

type writeFileIn struct {
	Session  string `json:"session" jsonschema:"session ID from connect, such as s1"`
	Path     string `json:"path" jsonschema:"absolute local path of the file, such as C:\\Users\\Public\\notes.txt"`
	Content  string `json:"content" jsonschema:"the new content of the file"`
	Encoding string `json:"encoding,omitempty" jsonschema:"how content is given: utf-8 (default; written as UTF-8 without a BOM) or base64 (for any bytes)"`
	Note     string `json:"note,omitempty" jsonschema:"optional; a few plain words in the helpee's language (see connect's lang) shown in the helpee's activity list"`
}

type writeFileOut struct {
	Path  string `json:"path"`
	Bytes int64  `json:"bytes"`
}

// sessionIn is the input of tools that take only a session and a note.
type sessionIn struct {
	Session string `json:"session" jsonschema:"session ID from connect, such as s1"`
	Note    string `json:"note,omitempty" jsonschema:"optional; a few plain words in the helpee's language (see connect's lang) shown in the helpee's activity list"`
}

type screenViewOut struct {
	ScreenView bool `json:"screen_view"`
}

type endIn struct {
	Session string `json:"session" jsonschema:"session ID from connect, such as s1"`
}

type endOut struct{}

// toolErr is a tool error: isError result with msg as text.
func toolErr[Out any](msg string) (*mcp.CallToolResult, Out, error) {
	var zero Out
	return &mcp.CallToolResult{IsError: true, Content: []mcp.Content{&mcp.TextContent{Text: msg}}}, zero, nil
}

// textResult is a result with text as its only content.
func textResult(text string) *mcp.CallToolResult {
	return &mcp.CallToolResult{Content: []mcp.Content{&mcp.TextContent{Text: text}}}
}

// endReasons are the end reasons the agent is told about. Others, such as a
// reason made up by the helper side, are left out.
var endReasons = map[string]string{
	"idle":               "idle",
	"time limit":         "time limit",
	"helper closed":      "the helpee closed RemoteHelp",
	"connection lost":    "connection lost",
	"ended by supporter": "ended by the supporter",
	// Permanent sessions: the person at the PC ended it or turned permanent
	// access off.
	proto.ReasonEndedAtPC: "the person at the PC ended the session",
	proto.ReasonTurnedOff: "the person at the PC turned permanent access off; set it up again in a live session",
}

// sessionErr maps a Manager or Session error to the text the agent sees.
func sessionErr(err error) string {
	var ended *supporter.SessionEndedError
	switch {
	case errors.As(err, &ended) && endReasons[ended.Reason] != "":
		return "Session ended (" + endReasons[ended.Reason] + ")."
	case errors.Is(err, supporter.ErrSessionEnded):
		return "Session ended."
	case errors.Is(err, supporter.ErrApprovalDeclined):
		return "The supporter declined this change."
	case errors.Is(err, supporter.ErrStopped):
		return "The supporter stopped this command."
	case errors.Is(err, supporter.ErrScreenViewOff):
		return "Screen view is off. Ask the helpee with request_screen_view."
	}
	var old *supporter.TooOldError
	if errors.As(err, &old) {
		return tooOldText(old)
	}
	return err.Error()
}

// tooOldText is what the agent is told when the helper lacks a capability.
func tooOldText(e *supporter.TooOldError) string {
	return "This helper is too old for " + e.Feature() + "; ask the helpee to download the current helper.exe."
}

// knownCaps are the capabilities connect passes on, in this order.
var knownCaps = []string{proto.CapCancel, proto.CapSetMode, proto.CapFiles, proto.CapScreenshot,
	proto.CapSystemInfo, proto.CapPermanentSetup, proto.CapPermanent}

// helperCaps are the capabilities of the helper that sent h (the M2 set for
// one before 1.0): only known names, each once, so nothing the helper made
// up reaches the agent.
func helperCaps(h proto.Hello) []string {
	var out []string
	for _, c := range knownCaps {
		if h.Has(c) {
			out = append(out, c)
		}
	}
	return out
}

// helperVersion is the connect text about the helper's version v, and v for
// connect's result: "" unless it is a valid version, so nothing the helper
// made up reaches the agent.
func helperVersion(v string) (text, out string) {
	if v == "" {
		return "Helper version unknown (older than 1.0).", ""
	}
	pv, err := version.Parse(v)
	if err != nil {
		return "Helper version unknown.", ""
	}
	return "Helper version " + pv.String() + ".", pv.String()
}

// permanentErr maps a RequestPermanent error to the text the agent sees.
func permanentErr(err error) string {
	switch {
	case errors.Is(err, supporter.ErrNotConfirmed):
		return "The supporter did not confirm permanent access."
	case errors.Is(err, supporter.ErrPermanentDenied):
		return "The helpee did not allow permanent access."
	case errors.Is(err, supporter.ErrNotSupported):
		return tooOldText(&supporter.TooOldError{Cap: proto.CapPermanentSetup})
	}
	return sessionErr(err)
}

// connectErr maps a Connect error to the text the agent sees. device is the
// name or ID the agent gave if it connected to a PC with permanent access,
// "" for a code.
func connectErr(err error, device string) string {
	var unknown *supporter.UnknownDeviceError
	switch {
	case errors.As(err, &unknown):
		known := "none"
		if len(unknown.Known) > 0 {
			known = strings.Join(unknown.Known, ", ")
		}
		return fmt.Sprintf("Unknown PC %q. Known: %s.", unknown.Target, known)
	case errors.Is(err, secure.ErrWrongCode):
		return "Wrong code. Ask the helpee to read the new code shown on their screen."
	case errors.Is(err, relay.ErrNoSuchChannel):
		return "Code not found or expired. Ask the helpee for the current code."
	case errors.Is(err, relay.ErrBadToken):
		return "The relay rejected the supporter token. Run `supporter init` again."
	case errors.Is(err, relay.ErrRateLimited):
		return "Too many attempts. Wait a minute and try again."
	case errors.Is(err, supporter.ErrNoAnswer):
		return "The helpee did not answer the Allow prompt."
	case errors.Is(err, supporter.ErrDenied) && device != "":
		return "The person at the PC did not allow the session (they ended a session less than an hour ago)."
	case errors.Is(err, supporter.ErrDenied):
		return "The helpee did not allow the session."
	case errors.Is(err, supporter.ErrPCBusy):
		return "Someone else is connected to this PC. Try again later."
	case errors.Is(err, supporter.ErrPCDataFolder):
		return `The PC refused the session: its RemoteHelp data folder (%ProgramData%\RemoteHelp, usually C:\ProgramData\RemoteHelp) is not safe to use, because it was not made by RemoteHelp (it is a link, or is not owned by Administrators or SYSTEM). Nobody else is connected. Tell the human supporter: an administrator on that PC must delete the folder (permanent access, if it was set up, then has to be set up again); until then the PC refuses every session.`
	case errors.Is(err, supporter.ErrPCSessionLock):
		return `The PC refused the session: it could not check whether another session is running (its session lock in %ProgramData%\RemoteHelp failed). Try again; if it keeps failing, tell the human supporter that an administrator should check that folder on the PC.`
	case errors.Is(err, supporter.ErrPCRefused):
		return "The connection to the PC ended before the session started: its permanent access may have been turned off or replaced, or the connection dropped. Try again; if it keeps failing, set permanent access up again in a live session."
	case errors.Is(err, relay.ErrDeviceOffline):
		return device + " is offline. The PC must be switched on and connected to the internet."
	case errors.Is(err, relay.ErrDeviceBusy):
		return "Another connection to this PC is being set up. Try again in a minute."
	case errors.Is(err, relay.ErrNoSuchDevice):
		return "The relay does not know this PC any more: permanent access was turned off on the PC or removed. Set it up again in a live session."
	case errors.Is(err, secure.ErrPeerKey):
		return "The PC's key does not match the pairing. Do not trust this connection; tell the human supporter."
	}
	return sessionErr(err)
}

// permanentResult is the text of a finished request_permanent_access and
// whether it is an error. A bare *supporter.StaleRegistrationError means the
// pairing worked; joined with another error it did not. Either way the
// agent is told to ask the human supporter to remove the old registration.
func permanentResult(d supporter.Device, screenAway bool, err error) (string, bool) {
	var stale *supporter.StaleRegistrationError
	note := ""
	if errors.As(err, &stale) {
		note = fmt.Sprintf(" Note: the old registration %s could not be removed at the relay; ask the human supporter to run `supporter devices remove %s`.", stale.ID, stale.ID)
	}
	if err != nil && err != error(stale) {
		return permanentErr(err) + note, true
	}
	away := "not allowed"
	if screenAway {
		away = "allowed"
	}
	return fmt.Sprintf("Permanent access set up as %q (device %s). Screen view while away: %s. Connect later with connect(%q).", d.Name, d.ID, away, d.Name) + note, false
}

// permanentText is what connect tells the agent about a permanent session.
func permanentText(h proto.Hello) string {
	s := "Permanent session: scripts run as SYSTEM, so HKCU and $env:USERPROFILE are SYSTEM's. "
	if u := h.ConsoleUser; u == nil {
		s += "Nobody is logged in."
	} else {
		lock := "unlocked"
		if h.Locked {
			lock = "locked"
		}
		idle := "unknown"
		if h.IdleSec >= 0 {
			idle = fmt.Sprintf("%d min", h.IdleSec/60)
		}
		s += fmt.Sprintf("Logged in: %s (SID %s, profile %s; screen %s; idle %s). Use Registry::HKEY_USERS\\%s for their registry.", u.Name, u.SID, u.Profile, lock, idle, u.SID)
	}
	away := "not allowed"
	if h.ScreenAway {
		away = "allowed"
	}
	return s + " Screen view while away: " + away + "."
}

func unknown(id string) string { return fmt.Sprintf("Unknown session %s.", id) }

// getSession returns m's session id, or nil and the text the agent sees.
func getSession(m *supporter.Manager, id string) (*supporter.Session, string) {
	s, err := m.Get(id)
	switch {
	case errors.Is(err, supporter.ErrUnknownSession):
		return nil, unknown(id)
	case err != nil:
		return nil, sessionErr(err)
	}
	return s, ""
}

// langText tells the agent the helpee's language and which language to
// write notes in.
func langText(lang string) string {
	shown, notes := lang, "English"
	if shown == "" {
		shown = "unknown"
	}
	if l := strings.ToLower(lang); l == "de" || strings.HasPrefix(l, "de-") {
		notes = "German"
	}
	return fmt.Sprintf("Helpee language: %s. Write notes in %s.", shown, notes)
}

// fileContent returns how a read_file chunk is given to the agent: UTF-8
// text (a leading BOM removed), UTF-16 text decoded from a chunk that starts
// with a UTF-16 BOM, or base64 for anything else. Text is only returned if it
// gives back exactly the bytes read (apart from the BOM), so a chunk that
// cuts a character in two, or holds NUL bytes, is base64.
func fileContent(data []byte) (encoding, content string) {
	if len(data) >= 2 && (data[0] == 0xff && data[1] == 0xfe || data[0] == 0xfe && data[1] == 0xff) {
		if s, ok := decodeUTF16(data[2:], data[0] == 0xfe); ok {
			return "utf-16", s
		}
	} else if utf8.Valid(data) && bytes.IndexByte(data, 0) < 0 {
		return "utf-8", string(bytes.TrimPrefix(data, []byte{0xef, 0xbb, 0xbf}))
	}
	return "base64", base64.StdEncoding.EncodeToString(data)
}

// decodeUTF16 decodes b as UTF-16 (big-endian if be). It fails on an odd
// length, an unpaired surrogate or U+0000.
func decodeUTF16(b []byte, be bool) (string, bool) {
	if len(b)%2 != 0 {
		return "", false
	}
	units := make([]uint16, len(b)/2)
	for i := range units {
		if be {
			units[i] = uint16(b[2*i])<<8 | uint16(b[2*i+1])
		} else {
			units[i] = uint16(b[2*i+1])<<8 | uint16(b[2*i])
		}
	}
	for i := 0; i < len(units); i++ {
		switch u := units[i]; {
		case u == 0:
			return "", false
		case 0xd800 <= u && u < 0xdc00:
			if i+1 >= len(units) || units[i+1] < 0xdc00 || units[i+1] >= 0xe000 {
				return "", false
			}
			i++
		case 0xdc00 <= u && u < 0xe000:
			return "", false
		}
	}
	return string(utf16.Decode(units)), true
}

// New returns the MCP server for m's sessions.
func New(m *supporter.Manager) *mcp.Server {
	s := mcp.NewServer(&mcp.Implementation{Name: "remotehelp", Version: version.Version}, nil)

	mcp.AddTool(s, &mcp.Tool{
		Name:        "connect",
		Description: "Connect to a helpee's PC using the 8-digit code they read to you, or to a PC with permanent access by its name or ID (see list_devices; nobody needs to be at the PC). The helpee must allow it in the helper window; the human supporter chooses Supervised or Auto mode. The result gives the helpee's language (lang) to write notes in.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in connectIn) (*mcp.CallToolResult, connectOut, error) {
		id, h, err := m.Connect(ctx, in.Code)
		if err != nil {
			device := ""
			if _, _, perr := proto.ParseCode(in.Code); perr != nil {
				device = strings.TrimSpace(in.Code)
			}
			return toolErr[connectOut](connectErr(err, device))
		}
		out := connectOut{Session: id, Computer: h.Computer, User: h.User, OSVersion: h.OSVersion, Lang: h.Lang, Mode: string(h.Mode),
			Permanent: h.Permanent, Locked: h.Locked, IdleSec: h.IdleSec, ScreenAway: h.ScreenAway}
		if u := h.ConsoleUser; u != nil {
			out.ConsoleUser = &consoleUserOut{Name: u.Name, SID: u.SID, Profile: u.Profile}
		}
		vText, v := helperVersion(h.Version)
		out.Version, out.Caps = v, helperCaps(h)
		msg := fmt.Sprintf("Connected as %s to %s (user %s) in %s mode. %s %s", id, h.Computer, h.User, h.Mode, langText(h.Lang), vText)
		if h.Permanent {
			msg += " " + permanentText(h)
		}
		return textResult(msg), out, nil
	})

	mcp.AddTool(s, &mcp.Tool{
		Name:        "request_permanent_access",
		Description: "Ask to set up permanent access to this PC, so you can connect later by name with nobody at the PC. The human supporter confirms first, then the helpee must allow it in the helper window (2 min). pc_name is your label for the PC, such as \"Müller office\" (at most 40 characters, unique).",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in permanentIn) (*mcp.CallToolResult, permanentOut, error) {
		d, res, err := m.RequestPermanent(ctx, in.Session, in.PCName, in.Note)
		if errors.Is(err, supporter.ErrUnknownSession) {
			return toolErr[permanentOut](unknown(in.Session))
		}
		msg, isErr := permanentResult(d, res.ScreenAway, err)
		if isErr {
			return toolErr[permanentOut](msg)
		}
		return textResult(msg), permanentOut{ID: d.ID, Name: d.Name, ScreenAway: res.ScreenAway}, nil
	})

	mcp.AddTool(s, &mcp.Tool{
		Name:        "list_devices",
		Description: "List the PCs with permanent access: name, whether online, when last seen, and ID. Connect to one with connect(name).",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, _ listIn) (*mcp.CallToolResult, devicesOut, error) {
		infos, err := m.Devices(ctx)
		if infos == nil && err != nil {
			return toolErr[devicesOut](err.Error())
		}
		out := devicesOut{Devices: []deviceOut{}}
		var lines []string
		for _, i := range infos {
			out.Devices = append(out.Devices, deviceOut{ID: i.ID, Name: i.Name, Online: i.Online, LastSeen: i.LastSeen, Registered: i.Registered, RelayOnly: i.RelayOnly})
			lines = append(lines, i.Line(err != nil))
		}
		if len(lines) == 0 {
			lines = append(lines, "No PCs with permanent access.")
		}
		if err != nil {
			lines = append(lines, "Note: "+err.Error()+".")
		}
		return textResult(strings.Join(lines, "\n")), out, nil
	})

	mcp.AddTool(s, &mcp.Tool{
		Name:        "list_sessions",
		Description: "List the open sessions.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, _ listIn) (*mcp.CallToolResult, listOut, error) {
		out := listOut{Sessions: []sessionOut{}}
		for _, i := range m.List() {
			out.Sessions = append(out.Sessions, sessionOut{ID: i.ID, Computer: i.Computer, User: i.User, Mode: i.Mode, Started: i.Started})
		}
		return textResult(fmt.Sprintf("%d open session(s).", len(out.Sessions))), out, nil
	})

	mcp.AddTool(s, &mcp.Tool{
		Name:        "run_powershell",
		Description: "Run a Windows PowerShell 5.1 script as administrator on the helpee's PC. In Supervised mode, scripts that may change the PC wait for the human supporter's approval. Output is UTF-8; each stream is capped at 1 MiB, and both are cut further (truncated is set) if the result would not fit in one message.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in runIn) (*mcp.CallToolResult, runOut, error) {
		sess, msg := getSession(m, in.Session)
		if sess == nil {
			return toolErr[runOut](msg)
		}
		// No server-side deadline: an approval dialog can wait for the human.
		res, err := sess.Run(ctx, in.Script, clampTimeout(in.TimeoutSec), in.Note)
		if err != nil {
			return toolErr[runOut](sessionErr(err))
		}
		out := runOut{Stdout: res.Stdout, Stderr: res.Stderr, ExitCode: res.ExitCode, Truncated: res.Truncated, TimedOut: res.TimedOut, DurationMs: res.DurationMs}
		return textResult(fmt.Sprintf("Exit code %d (%d ms).\n--- stdout ---\n%s\n--- stderr ---\n%s", res.ExitCode, res.DurationMs, res.Stdout, res.Stderr)), out, nil
	})

	mcp.AddTool(s, &mcp.Tool{
		Name: "read_file",
		Description: "Read a file on the helpee's PC; no approval needed. Returns up to max_bytes (default 64 KiB, at most 1 MiB) starting at offset. " +
			"encoding says how content is given: utf-8 (the chunk is UTF-8 text; a leading BOM is removed), utf-16 (the chunk starts with a UTF-16 BOM; decoded to text), " +
			"or base64 (anything else, such as binary data or a chunk that cuts a character in two). " +
			"bytes is the number of file bytes returned: while eof is false, use offset+bytes as the next offset to continue. " +
			"Paths must be absolute local paths such as C:\\Windows\\win.ini; UNC, device paths and alternate data streams are refused (use run_powershell for those).",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in readFileIn) (*mcp.CallToolResult, readFileOut, error) {
		sess, msg := getSession(m, in.Session)
		if sess == nil {
			return toolErr[readFileOut](msg)
		}
		maxBytes := in.MaxBytes
		if maxBytes <= 0 {
			maxBytes = defaultReadBytes
		}
		fd, err := sess.ReadFile(ctx, in.Path, in.Offset, maxBytes, in.Note)
		if err != nil {
			return toolErr[readFileOut](sessionErr(err))
		}
		enc, content := fileContent(fd.Data)
		out := readFileOut{Path: fd.Path, Size: fd.Size, Offset: fd.Offset, Bytes: len(fd.Data), EOF: fd.EOF, Encoding: enc, Content: content}
		status := fmt.Sprintf("Bytes %d to %d of %d (%s); end of file.", fd.Offset, fd.Offset+int64(len(fd.Data)), fd.Size, enc)
		if !fd.EOF {
			status = fmt.Sprintf("Bytes %d to %d of %d (%s); more follows: next offset %d.", fd.Offset, fd.Offset+int64(len(fd.Data)), fd.Size, enc, fd.Offset+int64(len(fd.Data)))
		}
		return &mcp.CallToolResult{Content: []mcp.Content{&mcp.TextContent{Text: content}, &mcp.TextContent{Text: status}}}, out, nil
	})

	mcp.AddTool(s, &mcp.Tool{
		Name: "list_dir",
		Description: "List a folder on the helpee's PC; no approval needed. One line per entry: D (folder) or F (file), size in bytes, last modified time (RFC 3339), name. " +
			"Folders come first. At most 2000 entries; truncated is set if there are more.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in listDirIn) (*mcp.CallToolResult, listDirOut, error) {
		sess, msg := getSession(m, in.Session)
		if sess == nil {
			return toolErr[listDirOut](msg)
		}
		dl, err := sess.ListDir(ctx, in.Path, in.Note)
		if err != nil {
			return toolErr[listDirOut](sessionErr(err))
		}
		out := listDirOut{Path: dl.Path, Entries: make([]entryOut, 0, len(dl.Entries)), Truncated: dl.Truncated}
		var lines []string
		for _, e := range dl.Entries {
			out.Entries = append(out.Entries, entryOut{Name: e.Name, Dir: e.Dir, Size: e.Size, Modified: e.Modified})
			kind := "F"
			if e.Dir {
				kind = "D"
			}
			lines = append(lines, fmt.Sprintf("%s  %d  %s  %s", kind, e.Size, e.Modified.Format(time.RFC3339), e.Name))
		}
		if len(lines) == 0 {
			lines = append(lines, "(empty)")
		}
		if dl.Truncated {
			lines = append(lines, "(truncated)")
		}
		return textResult(strings.Join(lines, "\n")), out, nil
	})

	mcp.AddTool(s, &mcp.Tool{
		Name: "write_file",
		Description: "Create or replace a file on the helpee's PC with content: utf-8 text (default) or base64 for any bytes, at most 2 MiB. " +
			"The parent folder must exist; the file is replaced in one step. In Supervised mode every write waits for the human supporter's approval. " +
			"Paths must be absolute local paths such as C:\\Users\\Public\\notes.txt.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in writeFileIn) (*mcp.CallToolResult, writeFileOut, error) {
		var data []byte
		switch strings.ToLower(in.Encoding) {
		case "", "utf-8", "utf8":
			data = []byte(in.Content)
		case "base64":
			b, err := base64.StdEncoding.DecodeString(in.Content)
			if err != nil {
				return toolErr[writeFileOut]("content is not valid base64: " + err.Error())
			}
			data = b
		default:
			return toolErr[writeFileOut](fmt.Sprintf("Unknown encoding %q: use utf-8 or base64.", in.Encoding))
		}
		sess, msg := getSession(m, in.Session)
		if sess == nil {
			return toolErr[writeFileOut](msg)
		}
		// No server-side deadline: an approval dialog can wait for the human.
		w, err := sess.WriteFile(ctx, in.Path, data, in.Note)
		if err != nil {
			return toolErr[writeFileOut](sessionErr(err))
		}
		return textResult(fmt.Sprintf("Wrote %d bytes to %s.", w.Bytes, w.Path)), writeFileOut{Path: w.Path, Bytes: w.Bytes}, nil
	})

	mcp.AddTool(s, &mcp.Tool{
		Name: "screenshot",
		Description: "Take a screenshot of the helpee's whole screen (all monitors, scaled so the longer side is at most 1568 px, JPEG); no approval needed. " +
			"It works only while the helpee has screen view on, which is off by default: if it is off, ask with request_screen_view.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in sessionIn) (*mcp.CallToolResult, any, error) {
		sess, msg := getSession(m, in.Session)
		if sess == nil {
			return toolErr[any](msg)
		}
		img, err := sess.Screenshot(ctx, in.Note)
		if err != nil {
			return toolErr[any](sessionErr(err))
		}
		return &mcp.CallToolResult{Content: []mcp.Content{
			&mcp.ImageContent{Data: img.Data, MIMEType: img.MIME},
			&mcp.TextContent{Text: fmt.Sprintf("%d×%d screenshot", img.Width, img.Height)},
		}}, nil, nil
	})

	mcp.AddTool(s, &mcp.Tool{
		Name: "system_info",
		Description: "Get an overview of the helpee's PC as one JSON object: Windows version, hardware, memory, disks, network, devices with problems, Defender and more; no approval needed. " +
			"It takes a few seconds; a section that could not be read is null and named under errors.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in sessionIn) (*mcp.CallToolResult, map[string]any, error) {
		// An error result still carries an object: a nil map would be null,
		// which the output schema refuses.
		fail := func(msg string) (*mcp.CallToolResult, map[string]any, error) {
			res, _, _ := toolErr[any](msg)
			return res, map[string]any{}, nil
		}
		sess, msg := getSession(m, in.Session)
		if sess == nil {
			return fail(msg)
		}
		info, err := sess.SystemInfo(ctx, in.Note)
		if err != nil {
			return fail(sessionErr(err))
		}
		var out map[string]any
		if err := json.Unmarshal(info, &out); err != nil || out == nil {
			return fail("The helper sent system information that is not a JSON object.")
		}
		return textResult(string(info)), out, nil
	})

	mcp.AddTool(s, &mcp.Tool{
		Name: "request_screen_view",
		Description: "Ask the helpee to switch screen view on, so that screenshot works. The helpee sees the request with your note and answers Allow or Deny; " +
			"this waits for the answer. screen_view says whether screen view is now on. The helpee can switch it off again at any time.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in sessionIn) (*mcp.CallToolResult, screenViewOut, error) {
		sess, msg := getSession(m, in.Session)
		if sess == nil {
			return toolErr[screenViewOut](msg)
		}
		on, err := sess.AskScreenView(ctx, in.Note)
		if err != nil {
			return toolErr[screenViewOut](sessionErr(err))
		}
		text := "The helpee did not allow screen view."
		if on {
			text = "Screen view is on: you can take screenshots."
		}
		return textResult(text), screenViewOut{ScreenView: on}, nil
	})

	mcp.AddTool(s, &mcp.Tool{
		Name:        "end_session",
		Description: "End a session and disconnect from the helpee's PC.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in endIn) (*mcp.CallToolResult, endOut, error) {
		if err := m.End(ctx, in.Session); err != nil {
			if errors.Is(err, supporter.ErrUnknownSession) {
				return toolErr[endOut](unknown(in.Session))
			}
			return toolErr[endOut](sessionErr(err))
		}
		return textResult("Session " + in.Session + " ended."), endOut{}, nil
	})

	return s
}
