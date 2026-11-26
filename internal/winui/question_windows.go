package winui

import (
	"context"
	"time"
)

// AllowDelay is how long Allow stays disabled once a question opens, so a
// click meant for something else (the helpee was about to click where the
// button appears) cannot consent.
const AllowDelay = time.Second

// The connected banner's colours, as 0x00BBGGRR: white on green,
// RGB(46,125,50).
const (
	ConnectedFG = 0x00FFFFFF
	ConnectedBG = 0x00327D2E
)

// Call runs f on the UI thread and waits for it; false means the window is
// gone and f did not run. Don't call it on the UI thread.
func (w *Window) Call(f func()) bool {
	ran := make(chan struct{})
	w.Post(func() {
		f()
		close(ran)
	})
	select {
	case <-ran:
		return true
	case <-w.Destroyed():
		return false
	}
}

// Question is one Allow/Deny question; Info is what the caller needs to
// show and answer it.
type Question[T any] struct {
	Info   T
	answer chan bool // buffered: the answer is sent once
}

// NewQuestion makes a question about info.
func NewQuestion[T any](info T) *Question[T] {
	return &Question[T]{Info: info, answer: make(chan bool, 1)}
}

// AskerOptions are an Asker's buttons and hooks. The hooks run on the UI
// thread.
type AskerOptions[T any] struct {
	// Allow and Deny answer the question; neither should be the default
	// button, so Enter answers nothing. The Asker shows them while a
	// question is open and sets their OnClick.
	Allow, Deny *Control
	// Focus gets the keyboard focus when a question opens, so a key pressed
	// meanwhile can't answer it (nil: none).
	Focus *Control
	// Show shows a question's own text and controls; Hide hides them.
	Show, Hide func(info T)
	// OnAnswer (if not nil) runs when the user answers, before the
	// question closes (it may still read its controls).
	OnAnswer func(info T, yes bool)
	// Changed (if not nil) runs after a question opens or closes, to lay
	// the window out again.
	Changed func()
}

// Asker shows Allow/Deny questions in a window, one at a time: a new
// question answers the open one Deny. Allow stays disabled for a delay
// after a question opens, and the window is brought to the user's
// attention (Flash). Its methods, except Ask, run on the UI thread.
type Asker[T any] struct {
	w   *Window
	o   AskerOptions[T]
	cur *Question[T]
}

// NewAsker makes an Asker over w's Allow and Deny buttons (UI thread).
func NewAsker[T any](w *Window, o AskerOptions[T]) *Asker[T] {
	a := &Asker[T]{w: w, o: o}
	o.Allow.onClick = func() { a.Answer(true) }
	o.Deny.onClick = func() { a.Answer(false) }
	o.Allow.Show(false)
	o.Deny.Show(false)
	return a
}

// Open returns the open question, nil if none.
func (a *Asker[T]) Open() *Question[T] { return a.cur }

// Current returns the open question's Info, and whether one is open.
func (a *Asker[T]) Current() (T, bool) {
	if a.cur == nil {
		var zero T
		return zero, false
	}
	return a.cur.Info, true
}

// Show opens q, answering an open question Deny, with Allow disabled for
// delay, and flashes the window.
func (a *Asker[T]) Show(q *Question[T], delay time.Duration) {
	if old := a.cur; old != nil {
		a.close(old)
		old.answer <- false
	}
	a.cur = q
	a.o.Show(q.Info)
	if a.o.Focus != nil {
		a.o.Focus.Focus()
	}
	a.o.Allow.Enable(delay <= 0)
	if delay > 0 {
		time.AfterFunc(delay, func() {
			a.w.Post(func() {
				if a.cur == q {
					a.o.Allow.Enable(true)
				}
			})
		})
	}
	a.o.Allow.Show(true)
	a.o.Deny.Show(true)
	a.changed()
	a.w.Flash()
}

func (a *Asker[T]) changed() {
	if a.o.Changed != nil {
		a.o.Changed()
	}
}

// close hides q if it is still open, without answering it.
func (a *Asker[T]) close(q *Question[T]) bool {
	if q == nil || a.cur != q {
		return false
	}
	a.cur = nil
	a.o.Hide(q.Info)
	a.o.Allow.Show(false)
	a.o.Deny.Show(false)
	a.changed()
	return true
}

// Answer answers the open question (as Allow or Deny would).
func (a *Asker[T]) Answer(yes bool) {
	q := a.cur
	if q == nil {
		return
	}
	if a.o.OnAnswer != nil {
		a.o.OnAnswer(q.Info, yes)
	}
	a.close(q)
	q.answer <- yes
}

// Cancel closes the open question, if any, answering it Deny.
func (a *Asker[T]) Cancel() {
	if q := a.cur; a.close(q) {
		q.answer <- false
	}
}

// Ask runs before (if not nil) and opens q on the UI thread, then waits
// for the answer. It returns false, closing q, when ctx ends, and false if
// the window is gone. Call it from any goroutine but the UI thread.
func (a *Asker[T]) Ask(ctx context.Context, q *Question[T], delay time.Duration, before func()) bool {
	if ctx.Err() != nil || !a.w.Call(func() {
		if before != nil {
			before()
		}
		a.Show(q, delay)
	}) {
		return false
	}
	select {
	case yes := <-q.answer:
		return yes
	case <-ctx.Done():
		a.w.Call(func() { a.close(q) })
		return false
	case <-a.w.Destroyed():
		return false
	}
}
