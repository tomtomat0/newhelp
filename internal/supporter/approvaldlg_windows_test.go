package supporter

import (
	"context"
	"errors"
	"strings"
	"testing"
	"time"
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

// onDialog runs f on d's UI thread and waits for it; false if the window
// is gone.
func onDialog(d *approvalDialog, f func()) bool {
	ran := make(chan struct{})
	d.w.Post(func() {
		f()
		close(ran)
	})
	select {
	case <-ran:
		return true
	case <-d.w.Destroyed():
		return false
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
	d, done := testDialog(t, context.Background(), a, 300*time.Millisecond)

	onDialog(d, func() {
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
		if got := d.title.Text(); got != "Script:" {
			t.Errorf("title %q", got)
		}
		if d.decline.Text() != "Decline" || d.approve.Text() != "Approve" || !d.decline.Enabled() {
			t.Errorf("buttons %q (enabled %v), %q", d.decline.Text(), d.decline.Enabled(), d.approve.Text())
		}
		if d.approve.Enabled() {
			t.Error("Approve enabled before the delay")
		}
	})

	time.Sleep(400 * time.Millisecond) // past the delay
	onDialog(d, func() {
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
	onDialog(d, func() { d.approve.Click() })
	select {
	case r := <-done:
		t.Fatalf("a click on Approve before the delay answered %v, %v", r.ok, r.err)
	case <-time.After(200 * time.Millisecond):
	}
	onDialog(d, func() { d.decline.Click() })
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

// TestApprovalDialogCloseDeclines: the close box (and Esc, which acts like
// it) declines, even once Approve is enabled.
func TestApprovalDialogCloseDeclines(t *testing.T) {
	d, done := testDialog(t, context.Background(), runApproval("Restart-Service Spooler", "r"), 0)
	onDialog(d, func() {
		if !d.approve.Enabled() {
			t.Error("Approve disabled with no delay")
		}
		d.close()
	})
	if r := waitResult(t, done); r.ok || r.err != nil {
		t.Fatalf("showApproval = %v, %v after close; want false, nil", r.ok, r.err)
	}
	waitGone(t, d)
}

// TestApprovalDialogLongBody: a body over 256 KiB is cut with the warning
// shown above it, and a write shows its path in the header.
func TestApprovalDialogLongBody(t *testing.T) {
	data := []byte(strings.Repeat("echo hi\r\n", 40000)) // 360000 bytes
	p := `C:\Users\Public\x.bat`
	a := Approval{SessionID: "s1", Computer: "OMA-PC", Action: ActionWrite, Path: p, Body: writeApprovalBody(p, data), Reason: "writes a file"}
	d, _ := testDialog(t, context.Background(), a, 0)
	onDialog(d, func() {
		if !d.warning.Visible() || !strings.HasPrefix(d.warning.Text(), "Only the first 256 KiB") || !strings.HasSuffix(d.warning.Text(), "reviewed the full file.") {
			t.Errorf("warning %q (shown %v)", d.warning.Text(), d.warning.Visible())
		}
		if got := d.title.Text(); got != "File:" {
			t.Errorf("title %q", got)
		}
		if got, want := d.header.Text(), "The AI agent wants to write a file on OMA-PC (session s1).\nReason: writes a file\nPath: "+p; got != want {
			t.Errorf("header %q, want %q", got, want)
		}
		if b := d.body.Text(); !strings.HasSuffix(b, "\n… (truncated)") || len(b) > 256<<10+20 {
			t.Errorf("body of %d bytes, ending %q", len(b), b[max(len(b)-30, 0):])
		}
		_, y, _, cy := d.body.Rect()
		_, by, _, _ := d.decline.Rect()
		if cy < 150 || y+cy > by {
			t.Errorf("body at y %d, height %d; buttons at %d", y, cy, by)
		}
	})
}
