package winui

var (
	procSetTimer  = user32.NewProc("SetTimer")
	procKillTimer = user32.NewProc("KillTimer")
)

const (
	wmTimer = 0x0113

	markerSize = 18 // DIPs
	stepRow    = 32 // a step's row height, DIPs
	stepGap    = 10 // between the marker and the label
	spinMS     = 80
	spinStep   = 30 // degrees per tick
)

// Steps is a checklist: one row per label, each with a marker for its
// state. Windows Narrator reads the labels; the markers are decoration.
type Steps struct {
	w       *Window
	rows    []stepRowControls
	timerID uintptr
	timerOn bool
}

type stepRowControls struct {
	marker, label *Control
}

// Steps adds a checklist at x, y, cx DIPs wide, one row of 32 DIPs for each
// of labels, all StepTodo.
func (w *Window) Steps(x, y, cx int, labels []string) *Steps {
	s := &Steps{w: w}
	for i, l := range labels {
		ry := y + i*stepRow
		m := w.add(kindMarker, "STATIC", ssOwnerDraw, 0, x, ry+(stepRow-markerSize)/2, markerSize, markerSize, "")
		lc := w.Label(x+markerSize+stepGap, ry, cx-markerSize-stepGap, stepRow, l)
		lc.SetSingleLine(true)
		s.rows = append(s.rows, stepRowControls{m, lc})
	}
	return s
}

// Set sets the state of step i; an index outside the list is ignored. The
// spinner of running steps turns on an 80 ms timer that stops once no step
// is running.
func (s *Steps) Set(i int, st StepState) {
	if i < 0 || i >= len(s.rows) {
		return
	}
	m := s.rows[i].marker
	m.mark = st
	m.angle = 0
	m.redraw()
	s.syncTimer()
}

// State returns the state of step i (StepTodo for an index outside the list).
func (s *Steps) State(i int) StepState {
	if i < 0 || i >= len(s.rows) {
		return StepTodo
	}
	return s.rows[i].marker.mark
}

// Show shows or hides every row.
func (s *Steps) Show(on bool) {
	for _, r := range s.rows {
		r.marker.Show(on)
		r.label.Show(on)
	}
}

func (s *Steps) running() bool {
	for _, r := range s.rows {
		if r.marker.mark == StepRunning {
			return true
		}
	}
	return false
}

// syncTimer starts the spinner timer when a step runs and stops it when none
// does.
func (s *Steps) syncTimer() {
	w := s.w
	switch run := s.running(); {
	case run && !s.timerOn:
		if s.timerID == 0 {
			w.nextTimer++
			s.timerID = w.nextTimer
		}
		if w.timers == nil {
			w.timers = map[uintptr]func(){}
		}
		w.timers[s.timerID] = s.tick
		procSetTimer.Call(w.hwnd, s.timerID, spinMS, 0)
		s.timerOn = true
	case !run && s.timerOn:
		procKillTimer.Call(w.hwnd, s.timerID)
		delete(w.timers, s.timerID)
		s.timerOn = false
	}
}

// tick turns every running spinner one step.
func (s *Steps) tick() {
	for _, r := range s.rows {
		if r.marker.mark == StepRunning {
			r.marker.angle = (r.marker.angle + spinStep) % 360
			r.marker.redraw()
			procUpdateWindow.Call(r.marker.hwnd)
		}
	}
}

var procUpdateWindow = user32.NewProc("UpdateWindow")

// timer runs the function registered for a WM_TIMER id.
func (w *Window) timer(id uintptr) {
	if f := w.timers[id]; f != nil {
		f()
	}
}

// paintMarker draws a step's marker into r (pixels) of hdc.
func (c *Control) paintMarker(hdc uintptr, r rect) {
	w := c.w
	p := w.Palette()
	dc, full := hdc, r
	buf := newBuffer(hdc, r)
	if buf != nil {
		dc, full = buf.dc, rect{0, 0, buf.w, buf.h}
	}
	fillSolid(dc, full, c.backColor(p))
	k := float32(w.dpi) / 96
	cx, cy := float32(full.Left+full.Right)/2, float32(full.Top+full.Bottom)/2
	// The mark's colour on the Success / Danger discs.
	onDisc := p.OnAccent
	if p.HighContrast {
		onDisc = p.Background
	}
	switch c.mark {
	case StepDone:
		fillEllipse(dc, full, p.Success)
		strokeLines(dc, []pointF{{cx - 4.25*k, cy + 0.25*k}, {cx - 1.25*k, cy + 3.25*k}, {cx + 4.25*k, cy - 3*k}}, 1.75*k, onDisc)
	case StepFailed:
		fillEllipse(dc, full, p.Danger)
		strokeLines(dc, []pointF{{cx - 3.5*k, cy - 3.5*k}, {cx + 3.5*k, cy + 3.5*k}}, 1.75*k, onDisc)
		strokeLines(dc, []pointF{{cx + 3.5*k, cy - 3.5*k}, {cx - 3.5*k, cy + 3.5*k}}, 1.75*k, onDisc)
	case StepRunning:
		ring := inset(full, w.px(2))
		strokeArc(dc, ring, float32(c.angle), 270, w.px(2), p.Accent)
	default:
		strokeArc(dc, inset(full, w.px(2)), 0, 360, w.px(2), p.Border)
	}
	if buf != nil {
		buf.flush(r.Left, r.Top)
	}
}

// drawStatic answers WM_DRAWITEM for an owner-drawn static control (a pill
// or a step marker).
func (w *Window) drawStatic(dis *drawItemStruct) bool {
	c := w.byID[uint16(dis.CtlID)]
	if c == nil || c.hwnd != dis.HwndItem {
		return false
	}
	switch c.kind {
	case kindPill:
		c.paintPill(dis.HDC, dis.RcItem)
	case kindMarker:
		c.paintMarker(dis.HDC, dis.RcItem)
	default:
		return false
	}
	return true
}
