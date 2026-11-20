// Package mcpserver exposes the supporter's sessions as MCP tools for an AI
// agent. The tool descriptions are what the agent reads.
package mcpserver

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/secure"
	"github.com/tomtomat0/newhelp/internal/supporter"
)

const (
	defaultTimeout = 120 * time.Second
	maxTimeout     = 3600 * time.Second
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
	Code string `json:"code" jsonschema:"the 8-digit code the helpee read out"`
}

type connectOut struct {
	Session   string `json:"session"`
	Computer  string `json:"computer"`
	User      string `json:"user"`
	OSVersion string `json:"os_version"`
	Lang      string `json:"lang"`
	Mode      string `json:"mode"`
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
}

type runOut struct {
	Stdout     string `json:"stdout"`
	Stderr     string `json:"stderr"`
	ExitCode   int    `json:"exit_code"`
	Truncated  bool   `json:"truncated"`
	TimedOut   bool   `json:"timed_out"`
	DurationMs int64  `json:"duration_ms"`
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

// endReasons are the end reasons the agent is told about. Others, such as a
// reason made up by the helper side, are left out.
var endReasons = map[string]string{
	"idle":               "idle",
	"time limit":         "time limit",
	"helper closed":      "the helpee closed RemoteHelp",
	"connection lost":    "connection lost",
	"ended by supporter": "ended by the supporter",
}

// sessionErr maps a Manager error to the text the agent sees.
func sessionErr(err error) string {
	var ended *supporter.SessionEndedError
	switch {
	case errors.As(err, &ended) && endReasons[ended.Reason] != "":
		return "Session ended (" + endReasons[ended.Reason] + ")."
	case errors.Is(err, supporter.ErrSessionEnded):
		return "Session ended."
	case errors.Is(err, supporter.ErrApprovalDeclined):
		return "The supporter declined this change."
	}
	return err.Error()
}

// connectErr maps a Connect error to the text the agent sees.
func connectErr(err error) string {
	switch {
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
	case errors.Is(err, supporter.ErrDenied):
		return "The helpee did not allow the session."
	}
	return sessionErr(err)
}

// isUnknown reports whether err comes from Manager not knowing the session.
func isUnknown(err error) bool {
	return err != nil && !errors.Is(err, supporter.ErrSessionEnded) && strings.HasPrefix(err.Error(), "no session ")
}

func unknown(id string) string { return fmt.Sprintf("Unknown session %s.", id) }

// New returns the MCP server for m's sessions.
func New(m *supporter.Manager) *mcp.Server {
	s := mcp.NewServer(&mcp.Implementation{Name: "remotehelp", Version: "0.1.0"}, nil)

	mcp.AddTool(s, &mcp.Tool{
		Name:        "connect",
		Description: "Connect to a helpee's PC using the 8-digit code they read to you. The helpee must allow it in the helper window; the human supporter chooses Supervised or Auto mode.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in connectIn) (*mcp.CallToolResult, connectOut, error) {
		id, h, err := m.Connect(ctx, in.Code)
		if err != nil {
			return toolErr[connectOut](connectErr(err))
		}
		out := connectOut{Session: id, Computer: h.Computer, User: h.User, OSVersion: h.OSVersion, Lang: h.Lang, Mode: string(h.Mode)}
		return &mcp.CallToolResult{Content: []mcp.Content{&mcp.TextContent{
			Text: fmt.Sprintf("Connected as %s to %s (user %s) in %s mode.", id, h.Computer, h.User, h.Mode)}}}, out, nil
	})

	mcp.AddTool(s, &mcp.Tool{
		Name:        "list_sessions",
		Description: "List the open sessions.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, _ listIn) (*mcp.CallToolResult, listOut, error) {
		out := listOut{Sessions: []sessionOut{}}
		for _, i := range m.List() {
			out.Sessions = append(out.Sessions, sessionOut{ID: i.ID, Computer: i.Computer, User: i.User, Mode: i.Mode, Started: i.Started})
		}
		return &mcp.CallToolResult{Content: []mcp.Content{&mcp.TextContent{Text: fmt.Sprintf("%d open session(s).", len(out.Sessions))}}}, out, nil
	})

	mcp.AddTool(s, &mcp.Tool{
		Name:        "run_powershell",
		Description: "Run a Windows PowerShell 5.1 script as administrator on the helpee's PC. In Supervised mode, scripts that may change the PC wait for the human supporter's approval. Output is UTF-8; each stream is capped at 1 MiB, and both are cut further (truncated is set) if the result would not fit in one message.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in runIn) (*mcp.CallToolResult, runOut, error) {
		sess, err := m.Get(in.Session)
		if err != nil {
			if isUnknown(err) {
				return toolErr[runOut](unknown(in.Session))
			}
			return toolErr[runOut](sessionErr(err))
		}
		// No server-side deadline: an approval dialog can wait for the human.
		res, err := sess.Run(ctx, in.Script, clampTimeout(in.TimeoutSec))
		if err != nil {
			return toolErr[runOut](sessionErr(err))
		}
		out := runOut{Stdout: res.Stdout, Stderr: res.Stderr, ExitCode: res.ExitCode, Truncated: res.Truncated, TimedOut: res.TimedOut, DurationMs: res.DurationMs}
		return &mcp.CallToolResult{Content: []mcp.Content{&mcp.TextContent{
			Text: fmt.Sprintf("Exit code %d (%d ms).\n--- stdout ---\n%s\n--- stderr ---\n%s", res.ExitCode, res.DurationMs, res.Stdout, res.Stderr)}}}, out, nil
	})

	mcp.AddTool(s, &mcp.Tool{
		Name:        "end_session",
		Description: "End a session and disconnect from the helpee's PC.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in endIn) (*mcp.CallToolResult, endOut, error) {
		if err := m.End(ctx, in.Session); err != nil {
			if isUnknown(err) {
				return toolErr[endOut](unknown(in.Session))
			}
			return toolErr[endOut](err.Error())
		}
		return &mcp.CallToolResult{Content: []mcp.Content{&mcp.TextContent{Text: "Session " + in.Session + " ended."}}}, endOut{}, nil
	})

	return s
}
