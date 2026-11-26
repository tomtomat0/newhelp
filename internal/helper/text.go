package helper

import (
	"fmt"
	"strings"
	"unicode"
	"unicode/utf8"

	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/proto"
)

// maxNote is the most characters of a note the helpee is shown.
const maxNote = 80

// printable drops control characters (escape sequences, carriage returns)
// and bidirectional controls (embeddings, overrides, isolates and the
// left-to-right, right-to-left and Arabic letter marks) from text the
// supporter controls, so it can't rewrite the console or make text read
// differently than it is.
func printable(s string) string {
	return strings.Map(func(r rune) rune {
		switch {
		case unicode.IsControl(r),
			r >= 0x202A && r <= 0x202E,
			r >= 0x2066 && r <= 0x2069,
			r == 0x200E, r == 0x200F, r == 0x061C:
			return -1
		}
		return r
	}, s)
}

// noteOr returns the note the supporter sent with a request, made printable,
// trimmed and cut to maxNote characters, for the helpee's activity list; if
// nothing is left of it, it returns fallback.
func noteOr(note, fallback string) string {
	note = strings.TrimSpace(printable(note))
	if r := []rune(note); len(r) > maxNote {
		note = strings.TrimSpace(string(r[:maxNote]))
	}
	if note == "" {
		return fallback
	}
	return note
}

// pathDetail makes a path fit the helpee's activity list: printable, and
// cut to maxNote characters keeping its end (the file name), marked with "…".
func pathDetail(p string) string {
	p = printable(p)
	if utf8.RuneCountInString(p) <= maxNote {
		return p
	}
	r := []rune(p)
	return "…" + string(r[len(r)-(maxNote-1):])
}

// supporterName makes the supporter's name fit for the helpee's window or
// console: printable, trimmed and cut to maxNote characters.
func supporterName(name string) string {
	return noteOr(name, "?")
}

// modeText names mode for the helpee in lang, as the Allow question and the
// activity log say it: "changes need approval" or "automatic – changes
// without asking".
func modeText(lang string, mode proto.Mode) string {
	if mode == proto.ModeAuto {
		return i18n.T(lang, "mode_auto")
	}
	return i18n.T(lang, "mode_supervised")
}

// activityText is the helpee's activity log line for kind, without the
// time, in lang; mode tells whether a run was approved or automatic. ok is
// false for ActEnded, which the UI reports through Ended. Texts with a
// placeholder show detail in it; the others show detail after ": " when
// there is one. ActPermanentOn's detail is the supporter's name, which goes
// in the text, and after a "\n" the note, which goes after ": ".
func activityText(lang string, mode proto.Mode, kind ActivityKind, detail string) (line string, ok bool) {
	if kind == ActPermanentOn {
		// The supporter's name goes in the text, the note after it.
		name, note, _ := strings.Cut(detail, "\n")
		line = fmt.Sprintf(i18n.T(lang, "act_permanent_on"), supporterName(name))
		if note = noteOr(note, ""); note != "" {
			line += ": " + note
		}
		return line, true
	}
	detail = printable(detail)
	inText := true // the text has a %s for detail
	var key string
	switch kind {
	case ActConnected:
		key, detail = "connected", supporterName(detail)
	case ActRanReadOnly:
		key = "act_readonly"
	case ActRanChange:
		key = "act_change"
		if mode == proto.ModeAuto {
			key = "act_ran" // nothing was classified or approved in Auto mode
		}
	case ActApprovalAsked:
		key = "act_approval"
	case ActReadFile:
		key = "act_read_file"
	case ActListDir:
		key = "act_list_dir"
	case ActWroteFile:
		key = "act_wrote_file"
	case ActScreenshot:
		key, inText = "act_screenshot", false
	case ActSystemInfo:
		key, inText = "act_system_info", false
	case ActScreenViewAsked:
		key, inText = "act_screen_asked", false
	case ActStopped:
		key, inText = "act_stopped", false
	case ActModeSupervised:
		key, inText = "act_mode_supervised", false
	default:
		return "", false
	}
	line = i18n.T(lang, key)
	if inText {
		return fmt.Sprintf(line, detail), true
	}
	if detail = strings.TrimSpace(detail); detail != "" {
		line += ": " + detail
	}
	return line, true
}
