// Package proto defines the session messages exchanged between helper and
// supporter inside the encrypted channel, and the pairing-code format.
package proto

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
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
}

// Denied is sent by the helper when the helpee refuses the session.
type Denied struct{}

// Run asks the helper to execute a PowerShell script.
type Run struct {
	Script         string `json:"script"`
	TimeoutSec     int    `json:"timeout_sec,omitempty"`
	ApprovedSHA256 string `json:"approved_sha256,omitempty"`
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
