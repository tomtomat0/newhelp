package supporter

import (
	"context"
	"errors"
	"runtime"
	"strings"
	"time"

	"github.com/tomtomat0/newhelp/internal/winui"
)

// approveDelay is how long Approve stays disabled once the approval dialog
// is up, so a click or key press meant for another window cannot approve a
// change the supporter has not read.
const approveDelay = 2 * time.Second

// Approval dialog layout, in DIPs (pixels at 100 % scaling).
const (
	dlgWidth   = 640
	dlgHeight  = 520
	dlgMargin  = 12
	dlgButtonW = 100
	dlgButtonH = 30
	// dlgLineH is the height of a line of text in a text box, and
	// dlgScrollH room for a scroll bar and the box's edges.
	dlgLineH   = 17
	dlgScrollH = 26
	// dlgMinBody is the least height the body gets.
	dlgMinBody = 120
)

// approvalDialog is the window that asks the supporter to approve a change:
// the header in a small read-only text box, the body (script or file) in a
// large one, both scrollable, and Decline (the default) and Approve.
type approvalDialog struct {
	w *winui.Window
	// headerLines is how many lines the header has.
	headerLines                  int
	header, title, warning, body *winui.Control
	question, decline, approve   *winui.Control
	answer                       chan bool // buffered; gets the first answer
}

// showApproval shows a's approval dialog on its own locked OS thread and
// waits for the supporter: true for Approve, false for Decline, Esc or the
// close box. Approve stays disabled for delay and is never the default
// button; Decline is, and has the focus. If ctx ends first, the dialog is
// closed and showApproval returns false and ctx's error.
func showApproval(ctx context.Context, a Approval, delay time.Duration) (bool, error) {
	return runApprovalDialog(ctx, a, delay, false, nil)
}

// runApprovalDialog is showApproval; hidden keeps the window hidden and
// opened, if not nil, is called with the dialog once it is made (both for
// tests).
func runApprovalDialog(ctx context.Context, a Approval, delay time.Duration, hidden bool, opened func(*approvalDialog)) (bool, error) {
	if err := ctx.Err(); err != nil {
		return false, err
	}
	type made struct {
		d   *approvalDialog
		err error
	}
	ready := make(chan made, 1)
	loopDone := make(chan struct{})
	go func() {
		defer close(loopDone)
		runtime.LockOSThread()
		defer runtime.UnlockOSThread()
		d, err := newApprovalDialog(a, hidden)
		ready <- made{d, err}
		if err == nil {
			d.w.Loop()
		}
	}()
	m := <-ready
	if m.err != nil {
		return false, m.err
	}
	d := m.d
	defer func() {
		d.w.Destroy()
		<-loopDone
	}()

	enable := func() { d.w.Post(func() { d.approve.Enable(true) }) }
	if delay <= 0 {
		enable()
	} else {
		t := time.AfterFunc(delay, enable)
		defer t.Stop()
	}
	// Runs once Loop has shown the window.
	d.w.Post(func() {
		d.decline.Focus()
		d.w.Flash()
	})
	if opened != nil {
		opened(d)
	}

	select {
	case ok := <-d.answer:
		return ok, nil
	case <-ctx.Done():
		return false, ctx.Err()
	case <-d.w.Destroyed():
		select {
		case ok := <-d.answer:
			return ok, nil
		default:
			return false, errors.New("the approval dialog was closed")
		}
	}
}

// newApprovalDialog makes a's dialog with Approve disabled. The calling
// goroutine must have called runtime.LockOSThread and must then call
// d.w.Loop.
func newApprovalDialog(a Approval, hidden bool) (*approvalDialog, error) {
	d := &approvalDialog{answer: make(chan bool, 1)}
	w, err := winui.NewWindow(winui.Options{
		Title:     "RemoteHelp – approve change?",
		Width:     dlgWidth,
		Height:    dlgHeight,
		TopMost:   true,
		OnClose:   d.close,
		EscCloses: true,
		Hidden:    hidden,
		OnResize:  func(int, int) { d.layout() },
	})
	if err != nil {
		return nil, err
	}
	d.w = w

	noun, label := approvalNoun(a)
	shown, warning := approvalBody(a.Body, noun)
	header := dialogHeader(a)
	d.headerLines = strings.Count(header, "\n") + 1

	// Controls are made in Tab order: Decline before Approve.
	d.header = w.TextBox(0, 0, 0, 0, true, true)
	d.header.SetText(header)
	d.title = w.Label(0, 0, 0, 0, label+":")
	d.title.SetFont(9, true)
	d.warning = w.Label(0, 0, 0, 0, warning)
	d.warning.SetFont(9, true)
	d.warning.Show(warning != "")
	d.body = w.TextBox(0, 0, 0, 0, true, true)
	d.body.SetText(shown)
	d.question = w.Label(0, 0, 0, 0, "Allow this change?")
	d.question.SetFont(10, true)
	d.question.SetSingleLine(true)
	d.decline = w.Button(0, 0, 0, 0, "Decline", func() { d.finish(false) })
	d.approve = w.Button(0, 0, 0, 0, "Approve", func() { d.finish(true) })
	d.approve.Enable(false)
	d.decline.SetDefault()
	d.layout()
	return d, nil
}

// dialogHeader is a's header without the blank lines between its parts:
// each part is labelled and on lines of its own, and the header box has
// little room.
func dialogHeader(a Approval) string {
	return strings.ReplaceAll(approvalHeader(a), "\n\n", "\n")
}

// layout places the controls in the client area: the header as high as its
// lines need (at most two fifths of the window; it scrolls), the body below it taking the
// rest, the question and the buttons at the bottom (UI thread).
func (d *approvalDialog) layout() {
	if d.approve == nil {
		return // still being made
	}
	cx, cy := d.w.ClientSize()
	inner := cx - 2*dlgMargin
	buttonsY := cy - dlgMargin - dlgButtonH

	y := dlgMargin
	headerH := min(d.headerLines*dlgLineH+dlgScrollH, max(cy*2/5, 3*dlgLineH+dlgScrollH))
	d.header.Move(dlgMargin, y, inner, headerH)
	y += headerH + 10
	d.title.Move(dlgMargin, y, inner, 20)
	y += 20
	if d.warning.Visible() {
		d.warning.Move(dlgMargin, y, inner, 20)
		d.warning.Move(dlgMargin, y, inner, max(d.warning.TextHeight(), 20))
		_, _, _, h := d.warning.Rect()
		y += h + 4
	}
	d.body.Move(dlgMargin, y, inner, max(buttonsY-12-y, dlgMinBody))

	d.question.Move(dlgMargin, buttonsY, inner-2*dlgButtonW-24, dlgButtonH)
	d.approve.Move(cx-dlgMargin-2*dlgButtonW-8, buttonsY, dlgButtonW, dlgButtonH)
	d.decline.Move(cx-dlgMargin-dlgButtonW, buttonsY, dlgButtonW, dlgButtonH)
}

// finish answers v (unless already answered) and closes the dialog (UI
// thread).
func (d *approvalDialog) finish(v bool) {
	select {
	case d.answer <- v:
	default:
	}
	d.w.Destroy()
}

// close handles the close box and Esc: they decline (UI thread).
func (d *approvalDialog) close() { d.finish(false) }
