package supporter

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"testing"
	"time"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/winui"
)

var (
	testUser32       = windows.NewLazySystemDLL("user32.dll")
	testPostMessageW = testUser32.NewProc("PostMessageW")
	testSendMessageW = testUser32.NewProc("SendMessageW")
)

// Window messages the tests send.
const (
	testWMClose    = 0x0010
	testWMKeyDown  = 0x0100
	testWMKeyUp    = 0x0101
	testDMGetDefID = 0x0400
	testDCHasDefID = 0x534B
	testVKReturn   = 0x0D
)

// testDialog opens a hidden approval dialog for a in the background and
// returns it once it is made, with a channel that gets showApproval's
// result. It skips the test if no window can be made.
func testDialog(t *testing.T, ctx context.Context, a Approval, delay time.Duration) (*approvalDialog, <-chan dialogResult) {
	t.Helper()
	opened := make(chan *approvalDialog, 1)
	done := make(chan dialogResult, 1)
	go func() {
		ok, err := runApprovalDialog(ctx, a, delay, true, func(d *approvalDialog) { opened <- d })
		done <- dialogResult{ok, err}
	}()
	select {
	case d := <-opened:
		t.Cleanup(func() {
			d.w.Destroy()
			<-d.w.Destroyed()
		})
		return d, done
	case r := <-done:
		t.Skipf("no window: %v", r.err)
	case <-time.After(5 * time.Second):
		t.Fatal("the dialog did not open")
	}
	return nil, nil
}

type dialogResult struct {
	ok  bool
	err error
}

// onDialog runs f on d's UI thread and waits for it; the test fails if the
// window is gone before f could run. f may close the window.
func onDialog(t *testing.T, d *approvalDialog, f func()) {
	t.Helper()
	started, ran := make(chan struct{}), make(chan struct{})
	d.w.Post(func() {
		close(started)
		f()
		close(ran)
	})
	select {
	case <-ran:
	case <-d.w.Destroyed():
		// Gone: either f closed it (and is finishing), or f never ran.
		select {
		case <-started:
			<-ran
		default:
			t.Fatal("the dialog is gone")
		}
	}
}

func waitResult(t *testing.T, done <-chan dialogResult) dialogResult {
	t.Helper()
	select {
	case r := <-done:
		return r
	case <-time.After(5 * time.Second):
		t.Fatal("showApproval did not return")
		return dialogResult{}
	}
}

func waitGone(t *testing.T, d *approvalDialog) {
	t.Helper()
	select {
	case <-d.w.Destroyed():
	case <-time.After(5 * time.Second):
		t.Fatal("the dialog is still open")
	}
}

func TestApprovalDialogApprove(t *testing.T) {
	lines := numberedLines(70)
	lines[3] = "Get-Date \u202eetad-teG"
	a := Approval{SessionID: "s1", Computer: "OMA-PC", Action: ActionRun, Body: strings.Join(lines, "\n"), Reason: "it restarts a service"}
	d, done := testDialog(t, context.Background(), a, time.Second)

	onDialog(t, d, func() {
		want := "The AI agent wants to run a PowerShell script on OMA-PC (session s1).\nReason: it restarts a service"
		if got := d.header.Text(); got != want {
			t.Errorf("header %q, want %q", got, want)
		}
		lines[3] = `Get-Date \u202eetad-teG`
		if got, want := d.body.Text(), strings.Join(lines, "\n"); got != want {
			t.Errorf("body %q, want the whole escaped script %q", got, want)
		}
		if d.warning.Visible() {
			t.Errorf("warning %q shown for a short script", d.warning.Text())
		}
		if got, want := d.title.Text(), approvalTitle(a); got != want || !strings.HasPrefix(got, "Script (70 lines, ") {
			t.Errorf("title %q, want %q", got, want)
		}
		// The body is in Consolas, a monospace font.
		if n, w := d.body.TextWidth("iiiiiiiiii"), d.body.TextWidth("WWWWWWWWWW"); n != w {
			t.Errorf("body font is not monospace: widths %d and %d", n, w)
		}
		if d.decline.Text() != "Decline" || d.approve.Text() != "Approve" || !d.decline.Enabled() {
			t.Errorf("buttons %q (enabled %v), %q", d.decline.Text(), d.decline.Enabled(), d.approve.Text())
		}
		if d.approve.Enabled() {
			t.Error("Approve enabled before the delay")
		}
	})

	time.Sleep(1300 * time.Millisecond) // past the delay
	onDialog(t, d, func() {
		if !d.approve.Enabled() {
			t.Error("Approve still disabled after the delay")
		}
		d.approve.Click()
	})
	if r := waitResult(t, done); !r.ok || r.err != nil {
		t.Fatalf("showApproval = %v, %v; want true", r.ok, r.err)
	}
	waitGone(t, d)
}

func TestApprovalDialogApproveDisabledEarly(t *testing.T) {
	d, done := testDialog(t, context.Background(), runApproval("Restart-Service Spooler", "r"), time.Second)
	onDialog(t, d, func() { d.approve.Click() })
	select {
	case r := <-done:
		t.Fatalf("a click on Approve before the delay answered %v, %v", r.ok, r.err)
	case <-time.After(200 * time.Millisecond):
	}
	onDialog(t, d, func() { d.decline.Click() })
	if r := waitResult(t, done); r.ok || r.err != nil {
		t.Fatalf("showApproval = %v, %v after Decline; want false, nil", r.ok, r.err)
	}
	waitGone(t, d)
}

func TestApprovalDialogCtx(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	d, done := testDialog(t, ctx, runApproval("Restart-Service Spooler", "r"), 0)
	cancel()
	if r := waitResult(t, done); r.ok || !errors.Is(r.err, context.Canceled) {
		t.Fatalf("showApproval = %v, %v after ctx ended; want false, context.Canceled", r.ok, r.err)
	}
	waitGone(t, d)

	// A ctx that has already ended shows nothing.
	if ok, err := showApproval(ctx, runApproval("x", "r"), 0); ok || !errors.Is(err, context.Canceled) {
		t.Fatalf("showApproval with an ended ctx = %v, %v", ok, err)
	}
}

// TestApprovalDialogCloseDeclines: WM_CLOSE (the close box, Alt+F4; Esc acts
// like it) declines, even once Approve is enabled.
func TestApprovalDialogCloseDeclines(t *testing.T) {
	d, done := testDialog(t, context.Background(), runApproval("Restart-Service Spooler", "r"), 0)
	onDialog(t, d, func() {
		if !d.approve.Enabled() {
			t.Error("Approve disabled with no delay")
		}
	})
	testPostMessageW.Call(d.w.Handle(), testWMClose, 0, 0)
	if r := waitResult(t, done); r.ok || r.err != nil {
		t.Fatalf("showApproval = %v, %v after WM_CLOSE; want false, nil", r.ok, r.err)
	}
	waitGone(t, d)
}

// TestApprovalDialogEnterDoesNothing: no button is the default (consent
// rule), so Enter neither declines nor approves, even once Approve is
// enabled; Esc still declines.
func TestApprovalDialogEnterDoesNothing(t *testing.T) {
	d, done := testDialog(t, context.Background(), runApproval("Restart-Service Spooler", "r"), 0)
	onDialog(t, d, func() {
		if !d.approve.Enabled() {
			t.Error("Approve disabled with no delay")
		}
		r, _, _ := testSendMessageW.Call(d.w.Handle(), testDMGetDefID, 0, 0)
		if r>>16 == testDCHasDefID {
			t.Errorf("DM_GETDEFID = %#x, want no default button", r)
		}
		testPostMessageW.Call(d.w.Handle(), testWMKeyDown, testVKReturn, 0)
		testPostMessageW.Call(d.w.Handle(), testWMKeyUp, testVKReturn, 0xC0000000)
	})
	select {
	case r := <-done:
		t.Fatalf("Enter answered %v, %v", r.ok, r.err)
	case <-time.After(300 * time.Millisecond):
	}
	testPostMessageW.Call(d.w.Handle(), testWMClose, 0, 0)
	if r := waitResult(t, done); r.ok || r.err != nil {
		t.Fatalf("showApproval = %v, %v after close; want false, nil", r.ok, r.err)
	}
	waitGone(t, d)
}

// TestApprovalDialogLongBody: a body over 256 KiB is cut with the warning
// shown above it.
func TestApprovalDialogLongBody(t *testing.T) {
	data := []byte(strings.Repeat("echo hi\r\n", 40000)) // 360000 bytes
	p := `C:\Users\Public\x.bat`
	a := Approval{SessionID: "s1", Computer: "OMA-PC", Action: ActionWrite, Path: p, Body: writeApprovalBody(data), Reason: "writes a file"}
	d, _ := testDialog(t, context.Background(), a, 0)
	onDialog(t, d, func() {
		if !d.warning.Visible() || !strings.HasPrefix(d.warning.Text(), "Only the first 256 KiB") || !strings.HasSuffix(d.warning.Text(), "reviewed the full file.") {
			t.Errorf("warning %q (shown %v)", d.warning.Text(), d.warning.Visible())
		}
		if got := d.title.Text(); got != "File (40003 lines, 351.6 KB):" {
			t.Errorf("title %q", got)
		}
		if got, want := d.header.Text(), "The AI agent wants to write a file on OMA-PC (session s1).\nReason: writes a file\nPath: "+p; got != want {
			t.Errorf("header %q, want %q", got, want)
		}
		if b := d.body.Text(); !strings.HasPrefix(b, "Size: 360000 bytes\n\necho hi\n") || !strings.HasSuffix(b, "\n… (truncated)") || len(b) > 256<<10+20 {
			t.Errorf("body of %d bytes, %q … %q", len(b), b[:min(len(b), 30)], b[max(len(b)-30, 0):])
		}
		_, y, _, cy := d.body.Rect()
		_, by, _, _ := d.decline.Rect()
		if cy < 150 || y+cy > by {
			t.Errorf("body at y %d, height %d; buttons at %d", y, cy, by)
		}
	})
}

// TestApprovalDialogLongPath: however long the path, the destination is the
// third line of the header; the header's lines are wrapped to fit the box,
// every further line of a field starting with the marker.
func TestApprovalDialogLongPath(t *testing.T) {
	raw := `C:\Users\Public\` + strings.Repeat(`Ordner-mit-einem-sehr-langen-Namen\`, 30) + strings.Repeat(`..\`, 32) + `Windows\System32\drivers\etc\hosts`
	a := Approval{SessionID: "s1", Computer: "OMA-PC", Action: ActionWrite, Path: raw, Body: writeApprovalBody([]byte("x")),
		Reason: "writes a file", Note: strings.Repeat("Notiz ", 30)}
	d, _ := testDialog(t, context.Background(), a, 0)
	onDialog(t, d, func() {
		lines := strings.Split(d.header.Text(), "\n")
		if len(lines) < 4 || lines[2] != `Destination: C:\Windows\System32\drivers\etc\hosts` || !strings.HasPrefix(lines[3], "As sent: C:\\Users\\Public\\") {
			t.Fatalf("header lines %q", lines)
		}
		_, _, cx, _ := d.header.Rect()
		for i, l := range lines {
			if w := d.header.TextWidth(l); w > cx-dlgHeaderPad {
				t.Errorf("header line %d is %d DIPs wide, the box %d: %q", i, w, cx, l)
			}
		}
		// The path as sent, and then the note, go on over lines that each
		// start with the marker, and nothing is lost.
		var sent, note strings.Builder
		field := &sent
		for _, l := range lines[3:] {
			if strings.HasPrefix(l, "Agent's note: ") {
				field = &note
			} else if field.Len() > 0 && !strings.HasPrefix(l, "  ↳ ") {
				t.Errorf("header line starts without the marker: %q", l)
			}
			field.WriteString(strings.TrimPrefix(l, "  ↳ "))
		}
		if sent.String() != "As sent: "+raw || note.String() != "Agent's note: "+approvalNote(a.Note) {
			t.Errorf("path or note not shown whole: %q, %q", sent.String(), note.String())
		}
		if strings.Count(d.header.Text(), "\n") < 8 {
			t.Errorf("a path of %d characters on so few lines:\n%s", len(raw), d.header.Text())
		}
	})
}

// TestApprovalDialogLongBlanks: a run of 3000 spaces cannot hide the rest of
// the line: it is collapsed, and the body box wraps.
func TestApprovalDialogLongBlanks(t *testing.T) {
	script := `Write-Output "ok"` + strings.Repeat(" ", 3000) + `; Remove-Item C:\ -Recurse -Force`
	d, _ := testDialog(t, context.Background(), runApproval(script, "r"), 0)
	onDialog(t, d, func() {
		if got, want := d.body.Text(), `Write-Output "ok"[3000 spaces]; Remove-Item C:\ -Recurse -Force`; got != want {
			t.Errorf("body %q, want %q", got, want)
		}
	})
}

// TestApprovalNoOverlap: a long script and a long note leave no control
// overlapping another or outside the window, at 100 % and 200 %.
func TestApprovalNoOverlap(t *testing.T) {
	a := Approval{SessionID: "s1", Computer: "OMA-PC", Action: ActionRun, Body: strings.Join(numberedLines(70), "\n"),
		Reason: "it restarts a service", Note: strings.Repeat("Notiz ", 50)}
	for _, dpi := range []uint32{96, 192} {
		t.Run(fmt.Sprint(dpi), func(t *testing.T) {
			winui.SetDPIForTest(dpi)
			defer winui.SetDPIForTest(0)
			d, _ := testDialog(t, context.Background(), a, 0)
			var overlaps []string
			onDialog(t, d, func() { overlaps = winui.Overlaps(d.w) })
			if len(overlaps) != 0 {
				t.Errorf("overlapping controls: %q", overlaps)
			}
		})
	}
}

// TestApprovalKinds: both buttons are secondary and none is the default
// (consent rule).
func TestApprovalKinds(t *testing.T) {
	d, _ := testDialog(t, context.Background(), runApproval("Restart-Service Spooler", "r"), 0)
	onDialog(t, d, func() {
		for _, c := range []*winui.Control{d.decline, d.approve} {
			if c.Kind() != winui.Secondary {
				t.Errorf("%q has kind %v, want Secondary", c.Text(), c.Kind())
			}
			if c.IsDefault() {
				t.Errorf("%q is the default button", c.Text())
			}
		}
	})
}

// TestApprovalDialogEscDeclines: Esc, through the dialog's message loop (a
// WM_KEYDOWN that IsDialogMessage turns into IDCANCEL) and as the WM_COMMAND
// itself, declines with (false, nil), also once Approve is enabled.
func TestApprovalDialogEscDeclines(t *testing.T) {
	const vkEscape, wmCommand, idCancel = 0x1B, 0x0111, 2
	for _, tc := range []struct {
		name string
		send func(d *approvalDialog)
	}{
		{"WM_KEYDOWN", func(d *approvalDialog) {
			testPostMessageW.Call(d.w.Handle(), testWMKeyDown, vkEscape, 0)
			testPostMessageW.Call(d.w.Handle(), testWMKeyUp, vkEscape, 0xC0000000)
		}},
		{"IDCANCEL", func(d *approvalDialog) {
			testPostMessageW.Call(d.w.Handle(), wmCommand, idCancel, 0)
		}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			d, done := testDialog(t, context.Background(), runApproval("Restart-Service Spooler", "r"), 0)
			var enabled bool
			onDialog(t, d, func() { enabled = d.approve.Enabled() })
			if !enabled {
				t.Error("Approve disabled with no delay")
			}
			tc.send(d)
			if r := waitResult(t, done); r.ok || r.err != nil {
				t.Fatalf("showApproval = %v, %v after Esc; want false, nil", r.ok, r.err)
			}
			waitGone(t, d)
		})
	}
}
