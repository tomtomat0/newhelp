package helper

// PressChoice clicks choice i of the current page, as the user would (for
// tests of the flows that drive a SetupWindow). It runs on the UI thread.
func (s *SetupWindow) PressChoice(i int) {
	s.post(func() {
		if i >= 0 && i < len(s.choice) && s.choice[i].Visible() {
			s.choice[i].Click()
		}
	})
}

// PressButton clicks button k of the current page, counted from the left
// (the last is the primary one), as the user would. It runs on the UI thread.
func (s *SetupWindow) PressButton(k int) {
	s.post(func() {
		if k >= 0 && k < len(s.spec.btns) {
			s.btn[len(s.btn)-len(s.spec.btns)+k].Click()
		}
	})
}

// Notice returns the warning line ShowNotice set, "" if there is none. It
// waits for everything posted so far.
func (s *SetupWindow) Notice() (text string) {
	s.w.Call(func() { text = s.noticeText })
	return text
}

// Choices returns how many choices the current page shows. It waits for
// everything posted so far.
func (s *SetupWindow) Choices() (n int) {
	s.w.Call(func() {
		for _, c := range s.choice {
			if c.Visible() {
				n++
			}
		}
	})
	return n
}
