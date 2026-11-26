package winui

import (
	"context"
	"testing"
	"time"
)

type testInfo struct {
	name   string
	shown  bool
	before []bool
}

// newTestAsker makes a hidden window with a prompt, Allow and Deny and an
// Asker over them.
func newTestAsker(t *testing.T) (*Window, *Asker[*testInfo], *Control, *Control, *Control, *int) {
	t.Helper()
	var prompt, allow, deny *Control
	var a *Asker[*testInfo]
	changed := new(int)
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, func(w *Window) {
		prompt = w.Label(10, 10, 200, 20, "")
		deny = w.Button(110, 40, 80, 30, "Deny", nil)
		allow = w.Button(10, 40, 80, 30, "Allow", nil)
		focus := w.ListBox(10, 80, 200, 60)
		a = NewAsker(w, AskerOptions[*testInfo]{
			Allow: allow, Deny: deny, Focus: focus,
			Show: func(i *testInfo) { i.shown = true; prompt.SetText(i.name); prompt.Show(true) },
			Hide: func(i *testInfo) { i.shown = false; prompt.Show(false) },
			OnAnswer: func(i *testInfo, yes bool) {
				i.before = append(i.before, yes)
			},
			Changed: func() { *changed++ },
		})
		prompt.Show(false)
	})
	return w, a, prompt, allow, deny, changed
}

func TestAskerAllowDeny(t *testing.T) {
	w, a, prompt, allow, deny, changed := newTestAsker(t)
	if AllowDelay != time.Second {
		t.Fatalf("AllowDelay = %v, want 1s", AllowDelay)
	}
	for _, yes := range []bool{true, false} {
		info := &testInfo{name: "q"}
		ans := make(chan bool, 1)
		go func() { ans <- a.Ask(context.Background(), NewQuestion(info), 0, nil) }()
		waitAsk := time.Now().Add(10 * time.Second)
		for {
			var open bool
			onUI(t, w, func() { _, open = a.Current() })
			if open {
				break
			}
			if time.Now().After(waitAsk) {
				t.Fatal("question not opened")
			}
			time.Sleep(10 * time.Millisecond)
		}
		onUI(t, w, func() {
			if !prompt.Visible() || !allow.Visible() || !deny.Visible() || !allow.Enabled() {
				t.Error("question not shown with Allow enabled")
			}
			if allow.IsDefault() || deny.IsDefault() {
				t.Error("Allow or Deny is the default button")
			}
			if yes {
				allow.Click()
			} else {
				deny.Click()
			}
		})
		select {
		case got := <-ans:
			if got != yes {
				t.Errorf("answer %v, want %v", got, yes)
			}
		case <-time.After(10 * time.Second):
			t.Fatal("no answer")
		}
		onUI(t, w, func() {
			if prompt.Visible() || allow.Visible() || deny.Visible() || info.shown {
				t.Error("question still shown after the answer")
			}
			if len(info.before) != 1 || info.before[0] != yes {
				t.Errorf("OnAnswer got %v", info.before)
			}
			if *changed == 0 {
				t.Error("Changed never called")
			}
		})
	}
}

// TestAskerDelayCancelAndReplace: Allow stays disabled for the delay; ctx
// ending closes the question (no); a new question denies the old one;
// Cancel denies the open one.
func TestAskerDelayCancelAndReplace(t *testing.T) {
	w, a, _, allow, _, _ := newTestAsker(t)
	ctx, cancel := context.WithCancel(context.Background())
	ans := make(chan bool, 1)
	q1 := NewQuestion(&testInfo{name: "one"})
	go func() { ans <- a.Ask(ctx, q1, time.Hour, nil) }()
	waitOpen := func(want *Question[*testInfo]) {
		t.Helper()
		deadline := time.Now().Add(10 * time.Second)
		for {
			var cur *Question[*testInfo]
			onUI(t, w, func() { cur = a.Open() })
			if cur == want {
				return
			}
			if time.Now().After(deadline) {
				t.Fatal("question not opened")
			}
			time.Sleep(10 * time.Millisecond)
		}
	}
	waitOpen(q1)
	onUI(t, w, func() {
		if allow.Enabled() {
			t.Error("Allow enabled during the delay")
		}
		allow.Click() // ignored: disabled
	})
	cancel()
	if got := <-ans; got {
		t.Error("cancelled question answered yes")
	}
	onUI(t, w, func() {
		if _, open := a.Current(); open {
			t.Error("question open after ctx ended")
		}
	})

	// A second question denies the first.
	ans1, ans2 := make(chan bool, 1), make(chan bool, 1)
	qa, qb := NewQuestion(&testInfo{name: "a"}), NewQuestion(&testInfo{name: "b"})
	go func() { ans1 <- a.Ask(context.Background(), qa, 0, nil) }()
	waitOpen(qa)
	go func() { ans2 <- a.Ask(context.Background(), qb, 0, nil) }()
	if got := <-ans1; got {
		t.Error("replaced question answered yes")
	}
	waitOpen(qb)
	onUI(t, w, func() { a.Cancel() })
	if got := <-ans2; got {
		t.Error("cancelled question answered yes")
	}
	// before runs on the UI thread first.
	ran := false
	ans3 := make(chan bool, 1)
	q3 := NewQuestion(&testInfo{name: "c"})
	go func() { ans3 <- a.Ask(context.Background(), q3, 0, func() { ran = true }) }()
	waitOpen(q3)
	onUI(t, w, func() {
		if !ran {
			t.Error("before did not run")
		}
		a.Answer(true)
	})
	if !<-ans3 {
		t.Error("Answer(true) gave no")
	}
}

func TestWindowCall(t *testing.T) {
	w := testWindow(t, Options{Title: "test", Width: 300, Height: 200}, nil)
	var thread uint32
	if !w.Call(func() { thread = w.thread }) || thread == 0 {
		t.Fatal("Call did not run f")
	}
	w.Destroy()
	<-w.Destroyed()
	if w.Call(func() {}) {
		t.Error("Call on a destroyed window said it ran")
	}
}
