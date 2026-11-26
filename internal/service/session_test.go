package service_test

import (
	"bytes"
	"crypto/ed25519"
	"crypto/rand"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"testing"
	"time"

	"github.com/tomtomat0/newhelp/internal/device"
	"github.com/tomtomat0/newhelp/internal/link"
	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/service"
)

var shot = proto.Image{MIME: "image/png", Data: []byte("PNG!"), Width: 2, Height: 1}

// capturing answers capture with shot and everything else with yes.
func capturing(env proto.Envelope) (string, any) {
	if env.Type == link.TCapture {
		return link.TImage, shot
	}
	return yes(env)
}

func TestServiceSessionNobodyLoggedIn(t *testing.T) {
	r := newRig(t, screenAway(true))
	r.start()
	s, h := r.session(proto.ModeSupervised)
	if !h.Permanent || h.ConsoleUser != nil || h.IdleSec != -1 || h.Locked || !h.ScreenAway {
		t.Fatalf("hello = %+v, want permanent, no console user, idle -1, screen away", h)
	}
	if h.User != `NT AUTHORITY\SYSTEM` || h.Mode != proto.ModeSupervised || h.Lang != "en" {
		t.Fatalf("hello = %+v", h)
	}
	if env := s.request(proto.TRun, proto.Run{Script: "Get-Date", Note: "check the date"}); env.Type != proto.TResult {
		t.Fatalf("run: %s %s", env.Type, env.Body)
	}
	if r.exec.Calls() != 1 {
		t.Fatalf("exec calls = %d", r.exec.Calls())
	}
	wantError(t, s.request(proto.TScreenshot, proto.Screenshot{}), proto.ErrNobodyLoggedIn)
	wantError(t, s.request(proto.TAskScreenView, proto.AskScreenView{Note: "look"}), proto.ErrNobodyAtPC)
	s.end()

	r.eventually("summary", func() bool { return len(r.pending()) == 1 })
	sum := r.pending()[0]
	if sum.Supporter != "Tom" || !sum.Start.Equal(t0) || sum.ID == "" {
		t.Fatalf("summary = %+v", sum)
	}
	joined := strings.Join(sum.Lines, "\n")
	for _, want := range []string{"09:00  Session started with Tom", "09:00  Checked: check the date", "Session with Tom ended."} {
		if !strings.Contains(joined, want) {
			t.Errorf("summary lines %q lack %q", sum.Lines, want)
		}
	}
	// The activity log got the session too.
	if logs := strings.Join(r.Logs(), "\n"); !strings.Contains(logs, "Checked: check the date") {
		t.Errorf("activity log = %q", logs)
	}
}

func TestServiceSessionUserPresent(t *testing.T) {
	r := newRig(t, screenAway(true))
	r.sess.Logon(1, alice, true)
	r.start()
	p := r.part(1, link.KindPart, capturing)
	if err := p.lc.Notify(link.TIdle, link.Idle{Sec: 42}); err != nil {
		t.Fatal(err)
	}
	// A request after idle: the service has handled idle once it is answered.
	if _, err := p.request(link.TScreenToggle, link.ScreenToggle{On: false}); err != nil {
		t.Fatal(err)
	}
	r.clk.Advance(3 * time.Second)

	s, h := r.session(proto.ModeAuto)
	if h.ConsoleUser == nil || *h.ConsoleUser != alice || h.IdleSec != 45 || h.Locked || !h.ScreenAway {
		t.Fatalf("hello = %+v (console user %+v), want Alice, idle 45", h, h.ConsoleUser)
	}
	st := p.expectStatus(func(st link.Status) bool { return st.Connected })
	if st.Supporter != "Tom" || st.Mode != proto.ModeAuto || !st.ScreenOn || st.Lang != "en" {
		t.Fatalf("status = %+v", st)
	}
	if env := s.request(proto.TRun, proto.Run{Script: "Restart-Service x", Note: "restart the printer"}); env.Type != proto.TResult {
		t.Fatalf("run: %s %s", env.Type, env.Body)
	}
	var act link.Activity
	for !strings.Contains(act.Line, "restart the printer") {
		json.Unmarshal(p.expect(link.TActivity).Body, &act)
	}
	if act.Line != "09:00  Ran: restart the printer" {
		t.Fatalf("activity = %q", act.Line)
	}
	env := s.request(proto.TScreenshot, proto.Screenshot{Note: "see the error"})
	var img proto.Image
	json.Unmarshal(env.Body, &img)
	if env.Type != proto.TImage || !bytes.Equal(img.Data, shot.Data) {
		t.Fatalf("screenshot: %s %s", env.Type, env.Body)
	}
	p.expect(link.TCapture)
	s.end()
	p.expectStatus(func(st link.Status) bool { return !st.Connected })
	if n := len(r.pending()); n != 0 {
		t.Fatalf("%d summaries, want none: the client was there", n)
	}
}

func TestServiceScreenViewToggle(t *testing.T) {
	r := newRig(t, screenAway(false))
	r.sess.Logon(1, alice, true)
	r.start()
	p := r.part(1, link.KindPart, capturing)
	s, h := r.session(proto.ModeSupervised)
	if h.ScreenAway {
		t.Fatal("hello says screen away")
	}
	wantError(t, s.request(proto.TScreenshot, proto.Screenshot{}), proto.ErrScreenViewOff)
	if env, err := p.request(link.TScreenToggle, link.ScreenToggle{On: true}); err != nil || env.Type != link.TAck {
		t.Fatalf("screen_toggle: %+v, %v", env, err)
	}
	p.expectStatus(func(st link.Status) bool { return st.Connected && st.ScreenOn })
	if env := s.request(proto.TScreenshot, proto.Screenshot{}); env.Type != proto.TImage {
		t.Fatalf("screenshot after toggle: %s %s", env.Type, env.Body)
	}
	// Switched off again: refused again.
	p.request(link.TScreenToggle, link.ScreenToggle{On: false})
	wantError(t, s.request(proto.TScreenshot, proto.Screenshot{}), proto.ErrScreenViewOff)
	// ask_screen_view asks the console part.
	p.setAnswer(func(env proto.Envelope) (string, any) {
		if env.Type == link.TAskScreen {
			var q link.AskScreen
			json.Unmarshal(env.Body, &q)
			return link.TAnswer, link.Answer{Yes: q.Supporter == "Tom" && q.Note == "the dialog"}
		}
		return capturing(env)
	})
	env := s.request(proto.TAskScreenView, proto.AskScreenView{Note: "the dialog"})
	var sv proto.ScreenView
	json.Unmarshal(env.Body, &sv)
	if env.Type != proto.TScreenView || !sv.On {
		t.Fatalf("ask_screen_view: %s %s", env.Type, env.Body)
	}
	if env := s.request(proto.TScreenshot, proto.Screenshot{}); env.Type != proto.TImage {
		t.Fatalf("screenshot after yes: %s %s", env.Type, env.Body)
	}
}

func TestServiceNoPartCapture(t *testing.T) {
	r := newRig(t, screenAway(true))
	r.sess.Logon(1, alice, true)
	r.start()
	s, h := r.session(proto.ModeSupervised)
	if h.IdleSec != -1 {
		t.Fatalf("idle = %d without a part, want -1", h.IdleSec)
	}
	wantError(t, s.request(proto.TScreenshot, proto.Screenshot{}), "screen could not be captured: the session part is not running")
}

func TestServiceLockedScreen(t *testing.T) {
	r := newRig(t, screenAway(true))
	r.sess.Logon(1, alice, true)
	r.sess.SetLocked(1, true)
	r.start()
	r.part(1, link.KindPart, capturing)
	s, h := r.session(proto.ModeSupervised)
	if h.ConsoleUser == nil || !h.Locked {
		t.Fatalf("hello = %+v, want Alice and locked", h)
	}
	wantError(t, s.request(proto.TScreenshot, proto.Screenshot{}), proto.ErrScreenLocked)
	wantError(t, s.request(proto.TAskScreenView, proto.AskScreenView{}), proto.ErrNobodyAtPC)
	s.end()
	r.eventually("summary", func() bool { return len(r.pending()) == 1 })
}

func TestServiceRefusesWhenLocked(t *testing.T) {
	r := newRig(t)
	r.lock.Hold(true)
	r.start()
	s := r.connect(proto.ModeSupervised)
	wantError(t, s.recv(), proto.ErrPCBusy)
	if _, err := s.tryRecv(); err == nil {
		t.Fatal("session still open after busy")
	}
	if r.exec.Calls() != 0 {
		t.Fatal("a script ran")
	}
	// Once the other session is gone, it works.
	r.lock.Hold(false)
	s2, _ := r.session(proto.ModeSupervised)
	s2.end()
}

// TestServiceRefusesWhenLockFails: a session lock that fails (rather than
// being taken) refuses the session too, but tells the supporter what is
// wrong instead of "someone else is connected".
func TestServiceRefusesWhenLockFails(t *testing.T) {
	for _, c := range []struct {
		err  error
		want string
	}{
		{fmt.Errorf("device: C:\\ProgramData\\RemoteHelp: %w", device.ErrUnsafe), proto.ErrDataFolderUnsafe},
		{errors.New("disk on fire"), proto.ErrSessionLock},
	} {
		r := newRig(t)
		r.lock.Fail(c.err)
		r.start()
		s := r.connect(proto.ModeSupervised)
		wantError(t, s.recv(), c.want)
		if _, err := s.tryRecv(); err == nil {
			t.Fatal("session still open after a failed lock")
		}
		if r.exec.Calls() != 0 {
			t.Fatal("a script ran")
		}
		r.lock.Fail(nil)
		s2, _ := r.session(proto.ModeSupervised)
		s2.end()
	}
}

func TestServiceWrongSupporterKey(t *testing.T) {
	r := newRig(t)
	r.start()
	_, other, _ := ed25519.GenerateKey(rand.Reader)
	if s, err := r.dial(other); err == nil {
		s.send(proto.TStart, proto.Start{Mode: proto.ModeAuto})
		s.send(proto.TRun, proto.Run{Script: "evil"})
		if env, err := s.tryRecv(); err == nil {
			t.Fatalf("wrong key got %s %s", env.Type, env.Body)
		}
	}
	if r.exec.Calls() != 0 || r.lock.Tries() != 0 {
		t.Fatalf("exec calls %d, lock tries %d: want none", r.exec.Calls(), r.lock.Tries())
	}
	// The right key still works.
	s, _ := r.session(proto.ModeSupervised)
	s.end()
}

// endAtPC runs a session the client ends from the part.
func endAtPC(t *testing.T, r *rig, p *tpart) {
	t.Helper()
	s, _ := r.session(proto.ModeSupervised)
	env, err := p.request(link.TEndSession, link.EndSession{})
	if err != nil || env.Type != link.TAck {
		t.Fatalf("end_session: %+v, %v", env, err)
	}
	if reason := s.waitEnd(); reason != proto.ReasonEndedAtPC {
		t.Fatalf("end reason = %q, want %q", reason, proto.ReasonEndedAtPC)
	}
	r.eventually("lock released", func() bool { return !r.lock.Held() })
}

func TestEndAtPCThenAllow(t *testing.T) {
	r := newRig(t)
	r.sess.Logon(1, alice, true)
	r.start()
	p := r.part(1, link.KindPart, nil)
	endAtPC(t, r, p)
	if st, _ := r.store.State(); !st.LastClientEnd.Equal(t0) {
		t.Fatalf("LastClientEnd = %v, want %v", st.LastClientEnd, t0)
	}

	r.clk.Advance(10 * time.Minute)
	p.setAnswer(no)
	s := r.connect(proto.ModeAuto)
	var q link.AskAllow
	json.Unmarshal(p.expect(link.TAskAllow).Body, &q)
	if q.Supporter != "Tom" || q.Mode != proto.ModeAuto {
		t.Fatalf("ask_allow = %+v", q)
	}
	if env := s.recv(); env.Type != proto.TDenied {
		t.Fatalf("after No: %s %s, want denied", env.Type, env.Body)
	}
	r.eventually("lock released", func() bool { return !r.lock.Held() })

	p.setAnswer(yes)
	s, _ = r.session(proto.ModeSupervised)
	p.expect(link.TAskAllow)
	s.end()

	r.clk.Advance(51 * time.Minute) // 61 minutes after the End
	s, _ = r.session(proto.ModeSupervised)
	p.none(link.TAskAllow, 50*time.Millisecond)
	s.end()
}

func TestAllowAfterEndTimeout(t *testing.T) {
	r := newRig(t)
	r.sess.Logon(1, alice, true)
	r.start()
	p := r.part(1, link.KindPart, nil)
	endAtPC(t, r, p)
	p.setAnswer(nil) // the client does not answer
	s := r.connect(proto.ModeSupervised)
	p.expect(link.TAskAllow)
	if !r.clk.WaitPending(2*time.Minute, 1, waitLong) {
		t.Fatal("no 2 minute timeout for the Allow question")
	}
	r.clk.Advance(2 * time.Minute)
	if env := s.recv(); env.Type != proto.TDenied {
		t.Fatalf("no answer: %s %s, want denied", env.Type, env.Body)
	}
}

func TestAllowAfterEndLockedDenies(t *testing.T) {
	r := newRig(t)
	r.sess.Logon(1, alice, true)
	r.start()
	p := r.part(1, link.KindPart, yes)
	endAtPC(t, r, p)
	r.sess.SetLocked(1, true)
	r.svc.SessionEvent(service.Lock, 1)
	s := r.connect(proto.ModeSupervised)
	if env := s.recv(); env.Type != proto.TDenied {
		t.Fatalf("locked: %s %s, want denied", env.Type, env.Body)
	}
	p.none(link.TAskAllow, 50*time.Millisecond)

	// Unlocked but the part is gone: denied too.
	r.eventually("lock released", func() bool { return !r.lock.Held() })
	r.sess.SetLocked(1, false)
	r.svc.SessionEvent(service.Unlock, 1)
	p.lc.Close()
	<-p.done
	s = r.connect(proto.ModeSupervised)
	if env := s.recv(); env.Type != proto.TDenied {
		t.Fatalf("no part: %s %s, want denied", env.Type, env.Body)
	}
}

func TestAllowAfterEndNobodyLoggedIn(t *testing.T) {
	r := newRig(t)
	r.sess.Logon(1, alice, true)
	r.start()
	p := r.part(1, link.KindPart, nil)
	endAtPC(t, r, p)
	p.lc.Close()
	<-p.done
	r.sess.Logoff(1)
	r.svc.SessionEvent(service.Logoff, 1)
	r.clk.Advance(5 * time.Minute)
	s, h := r.session(proto.ModeSupervised) // unattended as usual
	if h.ConsoleUser != nil {
		t.Fatalf("hello = %+v", h)
	}
	s.end()
}
