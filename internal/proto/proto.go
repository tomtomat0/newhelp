// Package proto defines the session messages exchanged between helper and
// supporter inside the encrypted channel, and the pairing-code format.
package proto

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"time"
)

// Mode is the session mode chosen by the supporter.
type Mode string

const (
	ModeSupervised Mode = "supervised"
	ModeAuto       Mode = "auto"
)

// Message types carried in Envelope.Type.
const (
	TStart            = "start"
	THello            = "hello"
	TDenied           = "denied"
	TRun              = "run"
	TApprovalRequired = "approval_required"
	TResult           = "result"
	TEnd              = "end"
	TError            = "error"

	// Requests added in M2 and their replies.
	TReadFile      = "read_file"
	TFileData      = "file_data"
	TListDir       = "list_dir"
	TDirList       = "dir_list"
	TWriteFile     = "write_file"
	TWritten       = "written"
	TScreenshot    = "screenshot"
	TImage         = "image"
	TSystemInfo    = "system_info"
	TSysInfo       = "sys_info"
	TAskScreenView = "ask_screen_view"
	TScreenView    = "screen_view"

	// Controls the human supporter uses, added in M2. cancel stops the
	// request whose ID is the envelope's ID (no body, no reply of its own:
	// the request is answered with an error saying ErrStopped). set_mode
	// (body SetMode) is answered mode_set (body ModeSet) with the same ID.
	TCancel  = "cancel"
	TSetMode = "set_mode"
	TModeSet = "mode_set"

	// Permanent access, added in M3a: pair_request (body PairRequest) asks
	// the helpee to set up permanent access for the supporter; it is
	// answered pair_result (body PairResult) with the same ID.
	TPairRequest = "pair_request"
	TPairResult  = "pair_result"
)

// ErrScreenViewOff is the Error.Message the helper sends when a screenshot is
// asked for while the helpee has not switched screen view on.
const ErrScreenViewOff = "screen view is off"

// ErrStopped is the Error.Message the helper answers a request with when the
// supporter stopped it with cancel.
const ErrStopped = "stopped by the supporter"

// ErrOnlySupervised is the Error.Message the helper answers a set_mode with
// when it asks for any mode but supervised: the helpee allowed the session
// in its mode, so it may only become stricter.
const ErrOnlySupervised = "only supervised can be set"

// Error.Message texts of permanent access (M3a). ErrPCBusy answers start
// when another session holds the PC; ErrNobodyLoggedIn and ErrScreenLocked
// answer a screenshot when nobody is logged in or the screen is locked;
// ErrNobodyAtPC answers ask_screen_view in either case.
//
// ErrDataFolderUnsafe and ErrSessionLock answer start when the PC's session
// lock could not be taken although nobody else holds it, and the session is
// refused (fail closed): the data folder is not safe to use (a link, or not
// owned by Administrators or SYSTEM, for example made by a standard user),
// or the lock failed for another reason.
const (
	ErrPCBusy           = "someone else is connected to this PC"
	ErrDataFolderUnsafe = `the RemoteHelp data folder on this PC is not safe to use: %ProgramData%\RemoteHelp`
	ErrSessionLock      = "this PC could not check whether another session is running"
	ErrNobodyLoggedIn   = "nobody is logged in"
	ErrScreenLocked     = "the screen is locked"
	ErrNobodyAtPC       = "nobody is at the PC"
)

// End.Reason texts of permanent sessions: the person at the PC ended it, or
// turned permanent access off.
const (
	ReasonEndedAtPC = "ended at the PC"
	ReasonTurnedOff = "permanent access turned off"
)

// Envelope wraps every session message.
type Envelope struct {
	Type string          `json:"type"`
	ID   string          `json:"id,omitempty"`
	Body json.RawMessage `json:"body,omitempty"`
}

// Start is sent by the supporter to request a session in the given mode.
type Start struct {
	Mode Mode `json:"mode"`
}

// Hello is sent by the helper once the helpee has allowed the session.
type Hello struct {
	Computer  string `json:"computer"`
	User      string `json:"user"`
	OSVersion string `json:"os_version"`
	Lang      string `json:"lang"`
	Mode      Mode   `json:"mode"`

	// Set by the service in a permanent session (M3a). ConsoleUser is the
	// user logged in at the PC, nil when nobody is; Locked says their screen
	// is locked; IdleSec is how long they have not touched the PC (-1
	// unknown); ScreenAway says screen view starts on.
	Permanent   bool         `json:"permanent,omitempty"`
	ConsoleUser *ConsoleUser `json:"console_user,omitempty"`
	Locked      bool         `json:"locked,omitempty"`
	IdleSec     int64        `json:"idle_sec,omitempty"`
	ScreenAway  bool         `json:"screen_away,omitempty"`

	// Version is the helper's program version (M3b), such as "1.4.0"; ""
	// from a helper before 1.0. Caps lists the features it has (the Cap
	// constants); see Has.
	Version string   `json:"version,omitempty"`
	Caps    []string `json:"caps,omitempty"`
}

// Capabilities a helper lists in Hello.Caps: the requests and controls it
// handles. cancel and set_mode are the controls of the same names; files
// covers read_file, list_dir and write_file; screenshot covers screenshot
// and ask_screen_view; system_info and permanent_setup (pair_request) are
// those requests; permanent says the session is a permanent one.
const (
	CapCancel         = "cancel"
	CapSetMode        = "set_mode"
	CapFiles          = "files"
	CapScreenshot     = "screenshot"
	CapSystemInfo     = "system_info"
	CapPermanentSetup = "permanent_setup"
	CapPermanent      = "permanent"
)

// LegacyCaps are the capabilities of a helper whose hello lists none: one
// from before version 1.0, which has the M2 features. (A pre-1.0 helper
// with permanent access cannot be told apart from it, so it is treated the
// same.)
var LegacyCaps = []string{CapCancel, CapSetMode, CapFiles, CapScreenshot, CapSystemInfo}

// Has reports whether the helper that sent h has capability c: c is in
// Caps, or in LegacyCaps when Caps is nil.
func (h Hello) Has(c string) bool {
	caps := h.Caps
	if caps == nil {
		caps = LegacyCaps
	}
	for _, x := range caps {
		if x == c {
			return true
		}
	}
	return false
}

// ConsoleUser is the user logged in at the PC's console.
type ConsoleUser struct {
	Name    string `json:"name"`
	SID     string `json:"sid"`
	Profile string `json:"profile"`
}

// PairRequest asks the helpee to set up permanent access for the supporter
// under the name PCName. SupporterKey is the supporter's Ed25519 public key
// (32 bytes); Note says why, for the helpee.
type PairRequest struct {
	PCName       string `json:"pc_name"`
	SupporterKey []byte `json:"supporter_key"`
	Note         string `json:"note,omitempty"`
}

// PairResult is the reply to PairRequest. When the helpee allowed it,
// DeviceID and DeviceKey (the PC's Ed25519 public key) identify the PC, and
// ScreenAway says whether they allowed screen view in permanent sessions.
type PairResult struct {
	Allowed    bool   `json:"allowed"`
	DeviceID   string `json:"device_id,omitempty"`
	DeviceKey  []byte `json:"device_key,omitempty"`
	ScreenAway bool   `json:"screen_away,omitempty"`
}

// Denied is sent by the helper when the helpee refuses the session.
type Denied struct{}

// Run asks the helper to execute a PowerShell script.
type Run struct {
	Script         string `json:"script"`
	TimeoutSec     int    `json:"timeout_sec,omitempty"`
	ApprovedSHA256 string `json:"approved_sha256,omitempty"`
	// Note says in plain words what the request is for; the helpee's
	// activity list shows it. The same holds for Note in the other requests.
	Note string `json:"note,omitempty"`
}

// ReadFile asks for up to MaxBytes of a file, starting at Offset.
type ReadFile struct {
	Path     string `json:"path"`
	Offset   int64  `json:"offset,omitempty"`
	MaxBytes int    `json:"max_bytes,omitempty"`
	Note     string `json:"note,omitempty"`
}

// FileData is the reply to ReadFile: Data starts at Offset in a file of Size
// bytes, and EOF is set if it reaches the end.
type FileData struct {
	Path   string `json:"path"`
	Size   int64  `json:"size"`
	Offset int64  `json:"offset"`
	Data   []byte `json:"data"`
	EOF    bool   `json:"eof"`
}

// ListDir asks for the entries of a folder.
type ListDir struct {
	Path string `json:"path"`
	Note string `json:"note,omitempty"`
}

// DirEntry is one entry of a folder.
type DirEntry struct {
	Name     string    `json:"name"`
	Dir      bool      `json:"dir"`
	Size     int64     `json:"size"`
	Modified time.Time `json:"modified"`
}

// DirList is the reply to ListDir. Truncated is set if not every entry fit.
type DirList struct {
	Path      string     `json:"path"`
	Entries   []DirEntry `json:"entries"`
	Truncated bool       `json:"truncated,omitempty"`
}

// WriteFile asks the helper to replace a file with Data. In Supervised mode
// ApprovedSHA256 must be WriteHash(Path, Data).
type WriteFile struct {
	Path           string `json:"path"`
	Data           []byte `json:"data"`
	ApprovedSHA256 string `json:"approved_sha256,omitempty"`
	Note           string `json:"note,omitempty"`
}

// Written is the reply to WriteFile.
type Written struct {
	Path  string `json:"path"`
	Bytes int64  `json:"bytes"`
}

// Screenshot asks for a picture of the helpee's screen.
type Screenshot struct {
	Note string `json:"note,omitempty"`
}

// Image is the reply to Screenshot.
type Image struct {
	MIME   string `json:"mime"`
	Data   []byte `json:"data"`
	Width  int    `json:"width"`
	Height int    `json:"height"`
}

// SystemInfo asks for an overview of the helpee's PC.
type SystemInfo struct {
	Note string `json:"note,omitempty"`
}

// SysInfo is the reply to SystemInfo.
type SysInfo struct {
	Info json.RawMessage `json:"info"`
}

// AskScreenView asks the helpee to switch screen view on.
type AskScreenView struct {
	Note string `json:"note,omitempty"`
}

// ScreenView is the reply to AskScreenView: whether screen view is on.
type ScreenView struct {
	On bool `json:"on"`
}

// ApprovalRequired tells the supporter that a Run needs human approval.
type ApprovalRequired struct {
	Reason string `json:"reason"`
}

// Result is the outcome of a Run.
type Result struct {
	Stdout     string `json:"stdout"`
	Stderr     string `json:"stderr"`
	ExitCode   int    `json:"exit_code"`
	Truncated  bool   `json:"truncated,omitempty"`
	TimedOut   bool   `json:"timed_out,omitempty"`
	DurationMs int64  `json:"duration_ms"`
}

// End terminates the session; either side may send it.
type End struct {
	Reason string `json:"reason,omitempty"`
}

// SetMode asks the helper to switch the session's mode for every later
// request. Only ModeSupervised is accepted (Auto → Supervised).
type SetMode struct {
	Mode Mode `json:"mode"`
}

// ModeSet is the reply to SetMode: the session's mode now.
type ModeSet struct {
	Mode Mode `json:"mode"`
}

// Error reports a failure handling a message.
type Error struct {
	Message string `json:"message"`
}

// Encode builds a serialized Envelope. A nil body is omitted.
func Encode(typ, id string, body any) ([]byte, error) {
	env := Envelope{Type: typ, ID: id}
	if body != nil {
		b, err := json.Marshal(body)
		if err != nil {
			return nil, err
		}
		env.Body = b
	}
	return json.Marshal(env)
}

// Decode parses a serialized Envelope. The body is left raw for the caller.
func Decode(b []byte) (Envelope, error) {
	var env Envelope
	if err := json.Unmarshal(b, &env); err != nil {
		return Envelope{}, err
	}
	if env.Type == "" {
		return Envelope{}, errors.New("proto: message has no type")
	}
	return env, nil
}

// ScriptHash returns the lowercase hex SHA-256 of the script's UTF-8 bytes.
func ScriptHash(script string) string {
	sum := sha256.Sum256([]byte(script))
	return hex.EncodeToString(sum[:])
}

// WriteHash returns the lowercase hex SHA-256 of
// "write_file\x00" + path + "\x00" + hex(SHA-256(data)), which binds an
// approval to both the file and its new content. It is not domain-separated
// from ScriptHash, which hashes the bare script: a script whose text is
// exactly that string has the same hash. The two never mix because the
// helper checks a run's approved_sha256 only against ScriptHash and a
// write's only against WriteHash.
func WriteHash(path string, data []byte) string {
	dataSum := sha256.Sum256(data)
	sum := sha256.Sum256([]byte("write_file\x00" + path + "\x00" + hex.EncodeToString(dataSum[:])))
	return hex.EncodeToString(sum[:])
}
