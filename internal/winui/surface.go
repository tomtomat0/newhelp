package winui

import "strings"

// CardKind is how a card is drawn.
type CardKind int

const (
	// CardSurface is the surface fill with a border.
	CardSurface CardKind = iota
	// CardAccent is the accent surface with an accent border (a question).
	CardAccent
	// CardOutline is the window background with a border.
	CardOutline
)

// StepState is the state of one row of a Steps list.
type StepState int

const (
	StepTodo StepState = iota
	StepRunning
	StepDone
	StepFailed
)

// cardColors returns the fill and border of a card of kind k.
func cardColors(p Palette, k CardKind) (fill, border uint32) {
	switch k {
	case CardAccent:
		return p.AccentSurface, p.Accent
	case CardOutline:
		return p.Background, p.Border
	}
	return p.Surface, p.Border
}

// splitTime splits a list line that starts with a time ("HH:MM" or
// "HH:MM:SS") and a space into the time and the text after it (the spaces
// between them dropped). ok is false for any other line.
func splitTime(s string) (stamp, rest string, ok bool) {
	digit := func(i int) bool { return i < len(s) && s[i] >= '0' && s[i] <= '9' }
	n := 5
	if !(digit(0) && digit(1) && s[2:3] == ":" && digit(3) && digit(4)) {
		return "", s, false
	}
	if len(s) > 5 && s[5] == ':' {
		if !(digit(6) && digit(7)) {
			return "", s, false
		}
		n = 8
	}
	if len(s) <= n || s[n] != ' ' {
		return "", s, false
	}
	return s[:n], strings.TrimLeft(s[n:], " "), true
}
