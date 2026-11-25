package helper

import (
	"testing"

	"github.com/tomtomat0/newhelp/internal/proto"
)

// TestCancelAfterResultSendsResult: when the work finishes with a real
// result although the supporter asked to stop it, the real result is sent
// and the helpee is not told it was stopped.
func TestCancelAfterResultSendsResult(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.blockExec()
	h.exec.ignoreCtx = true
	h.run("r1", "Restart-Service Spooler", 0, "")
	h.waitStarted()
	h.send(proto.TCancel, "r1", nil)
	// Once r2's "busy" arrives, the cancel has been handled.
	h.run("r2", "Get-Date", 0, "")
	var e proto.Error
	h.recvType(proto.TError, "r2", &e)
	if e.Message != "busy" {
		t.Fatalf("r2 error %q, want busy", e.Message)
	}
	close(h.exec.block) // the command completes all the same
	var res proto.Result
	h.recvType(proto.TResult, "r1", &res)
	if res.Stdout != "fake output" || res.ExitCode != 3 {
		t.Fatalf("result %+v", res)
	}
	for _, a := range h.ui.Acts() {
		if a.kind == ActStopped {
			t.Fatalf("activity %+v logs a stop", h.ui.Acts())
		}
	}
}

// TestCancelScreenViewQuestion: a stopped screen view question is answered
// "stopped", not as if the helpee had said no.
func TestCancelScreenViewQuestion(t *testing.T) {
	h := started(t, proto.ModeAuto)
	h.ui.mu.Lock()
	h.ui.screenHold, h.ui.screenAsking = true, make(chan struct{}, 1)
	h.ui.mu.Unlock()
	h.send(proto.TAskScreenView, "a1", proto.AskScreenView{})
	<-h.ui.screenAsking
	h.send(proto.TCancel, "a1", nil)
	var e proto.Error
	h.recvType(proto.TError, "a1", &e)
	if e.Message != proto.ErrStopped {
		t.Fatalf("error %q, want %q", e.Message, proto.ErrStopped)
	}
}
