package mcpserver

import (
	"context"
	"encoding/json"
	"io"
	"log"
	"net/http/httptest"
	"path/filepath"
	"slices"
	"sync"
	"testing"
	"time"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/tomtomat0/newhelp/internal/helper"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/relay"
	"github.com/tomtomat0/newhelp/internal/supporter"
)

type fakeExec struct{}

func (fakeExec) Run(context.Context, string, time.Duration) (helper.ExecResult, error) {
	return helper.ExecResult{Stdout: "hello", Stderr: "warn", ExitCode: 3}, nil
}

type fakeClassifier struct{ ok bool }

func (f fakeClassifier) ReadOnly(context.Context, string) (bool, string, error) {
	return f.ok, "it changes something", nil
}

type fakeUI struct{}

func (fakeUI) AskAllow(context.Context, string, proto.Mode) bool { return true }
func (fakeUI) Activity(helper.ActivityKind, string)              {}
func (fakeUI) Ended(string)                                      {}
func (fakeUI) ScreenViewOn() bool                                { return false }
func (fakeUI) AskScreenView(context.Context, string) bool        { return false }

type fakeApprover struct {
	approve bool
	mu      sync.Mutex
	calls   int
}

func (a *fakeApprover) ChooseMode(context.Context) (proto.Mode, error) {
	return proto.ModeSupervised, nil
}
func (a *fakeApprover) Approve(context.Context, string, string, string, string) (bool, error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	a.calls++
	return a.approve, nil
}

// setup starts a relay and a helper and returns an MCP client session plus
// the helper's code.
func setup(t *testing.T, readOnly bool, approve bool) (*mcp.ClientSession, string) {
	t.Helper()
	acc, err := relay.LoadAccounts(filepath.Join(t.TempDir(), "accounts.json"))
	if err != nil {
		t.Fatal(err)
	}
	token, err := acc.Add("Tom")
	if err != nil {
		t.Fatal(err)
	}
	ts := httptest.NewUnstartedServer(relay.NewServer(acc, relay.Options{}).Handler())
	ts.Config.ErrorLog = log.New(io.Discard, "", 0)
	ts.Start()
	t.Cleanup(ts.Close)

	hctx, hcancel := context.WithCancel(context.Background())
	codes := make(chan string, 1)
	done := make(chan error, 1)
	d := helper.Deps{Exec: fakeExec{}, Classify: fakeClassifier{ok: readOnly}, UI: fakeUI{},
		Info: proto.Hello{Computer: "OMA-PC", User: "oma", OSVersion: "Windows 11", Lang: "de"}}
	go func() {
		done <- helper.RunClient(hctx, ts.URL, d, func(c string) {
			select {
			case codes <- c:
			default:
			}
		})
	}()
	t.Cleanup(func() {
		hcancel()
		select {
		case <-done:
		case <-time.After(5 * time.Second):
			t.Error("helper did not stop")
		}
	})
	var code string
	select {
	case code = <-codes:
	case <-time.After(5 * time.Second):
		t.Fatal("no code")
	}

	m := supporter.NewManager(&supporter.Client{RelayURL: ts.URL, Token: token, Approver: &fakeApprover{approve: approve}})
	srv := New(m)
	ct, st := mcp.NewInMemoryTransports()
	ctx, cancel := context.WithCancel(context.Background())
	ss, err := srv.Connect(ctx, st, nil)
	if err != nil {
		t.Fatal(err)
	}
	cs, err := mcp.NewClient(&mcp.Implementation{Name: "test", Version: "0"}, nil).Connect(ctx, ct, nil)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		cs.Close()
		ss.Wait()
		cancel()
		for _, s := range m.List() {
			m.End(context.Background(), s.ID)
		}
	})
	return cs, code
}

func call(t *testing.T, cs *mcp.ClientSession, name string, args any) *mcp.CallToolResult {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	res, err := cs.CallTool(ctx, &mcp.CallToolParams{Name: name, Arguments: args})
	if err != nil {
		t.Fatalf("CallTool %s: %v", name, err)
	}
	return res
}

func text(res *mcp.CallToolResult) string {
	s := ""
	for _, c := range res.Content {
		if tc, ok := c.(*mcp.TextContent); ok {
			s += tc.Text
		}
	}
	return s
}

func structured(t *testing.T, res *mcp.CallToolResult, v any) {
	t.Helper()
	b, err := json.Marshal(res.StructuredContent)
	if err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal(b, v); err != nil {
		t.Fatalf("structured content %s: %v", b, err)
	}
}

func TestToolsListed(t *testing.T) {
	cs, _ := setup(t, true, false)
	res, err := cs.ListTools(context.Background(), nil)
	if err != nil {
		t.Fatal(err)
	}
	var names []string
	for _, tl := range res.Tools {
		names = append(names, tl.Name)
	}
	slices.Sort(names)
	want := []string{"connect", "end_session", "list_sessions", "run_powershell"}
	if !slices.Equal(names, want) {
		t.Fatalf("tools = %v, want %v", names, want)
	}
}

func TestRunPowershellTool(t *testing.T) {
	cs, code := setup(t, true, false)
	res := call(t, cs, "connect", map[string]any{"code": code})
	if res.IsError {
		t.Fatalf("connect: %s", text(res))
	}
	var c struct {
		Session, Computer, User, OSVersion, Lang, Mode string
	}
	var raw map[string]any
	structured(t, res, &raw)
	structured(t, res, &c)
	if raw["session"] != "s1" || raw["computer"] != "OMA-PC" || raw["os_version"] != "Windows 11" || raw["mode"] != "supervised" || raw["lang"] != "de" || raw["user"] != "oma" {
		t.Fatalf("connect result = %v", raw)
	}

	res = call(t, cs, "list_sessions", map[string]any{})
	if res.IsError {
		t.Fatalf("list: %s", text(res))
	}
	var list struct {
		Sessions []supporter.SessionInfo `json:"sessions"`
	}
	structured(t, res, &list)
	if len(list.Sessions) != 1 || list.Sessions[0].ID != "s1" || list.Sessions[0].Computer != "OMA-PC" {
		t.Fatalf("list = %+v", list)
	}

	res = call(t, cs, "run_powershell", map[string]any{"session": "s1", "script": "Get-Date", "timeout_sec": 30})
	if res.IsError {
		t.Fatalf("run: %s", text(res))
	}
	var r map[string]any
	structured(t, res, &r)
	if r["stdout"] != "hello" || r["stderr"] != "warn" || r["exit_code"] != float64(3) || r["truncated"] != false || r["timed_out"] != false {
		t.Fatalf("result = %v", r)
	}
	if _, ok := r["duration_ms"]; !ok {
		t.Fatalf("no duration_ms in %v", r)
	}

	res = call(t, cs, "end_session", map[string]any{"session": "s1"})
	if res.IsError {
		t.Fatalf("end: %s", text(res))
	}
	res = call(t, cs, "run_powershell", map[string]any{"session": "s1", "script": "Get-Date"})
	if !res.IsError || text(res) != "Unknown session s1." {
		t.Fatalf("run after end = %v %q", res.IsError, text(res))
	}
}

func TestDeclinedIsToolError(t *testing.T) {
	cs, code := setup(t, false, false)
	call(t, cs, "connect", map[string]any{"code": code})
	res := call(t, cs, "run_powershell", map[string]any{"session": "s1", "script": "Restart-Service x"})
	if !res.IsError || text(res) != "The supporter declined this change." {
		t.Fatalf("declined = %v %q", res.IsError, text(res))
	}
}

func TestUnknownSession(t *testing.T) {
	cs, _ := setup(t, true, false)
	for _, tc := range []struct {
		tool string
		args map[string]any
	}{
		{"run_powershell", map[string]any{"session": "s9", "script": "Get-Date"}},
		{"end_session", map[string]any{"session": "s9"}},
	} {
		res := call(t, cs, tc.tool, tc.args)
		if !res.IsError || text(res) != "Unknown session s9." {
			t.Errorf("%s: %v %q", tc.tool, res.IsError, text(res))
		}
	}
}

func TestTimeoutClamp(t *testing.T) {
	for in, want := range map[int]time.Duration{0: 120 * time.Second, -5: 120 * time.Second, 10: 10 * time.Second, 99999: 3600 * time.Second} {
		if got := clampTimeout(in); got != want {
			t.Errorf("clampTimeout(%d) = %v, want %v", in, got, want)
		}
	}
}
