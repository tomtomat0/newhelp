package helper

import (
	"bufio"
	"fmt"
	"io"
	"os"
	"os/user"
	"strings"
	"time"
	"unicode"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/proto"
)

// ConsoleUI is the helpee's console window: it shows the code, asks whether
// to allow the supporter and keeps a plain-language activity log, in German
// or English. It implements UI.
type ConsoleUI struct {
	lang  string
	in    *bufio.Reader
	out   io.Writer
	codes int  // codes shown so far
	ended bool // Ended has been called
}

// NewConsoleUI returns a ConsoleUI on stdin and stdout in lang ("de" or "en").
func NewConsoleUI(lang string) *ConsoleUI {
	return newConsoleUI(lang, os.Stdin, os.Stdout)
}

func newConsoleUI(lang string, in io.Reader, out io.Writer) *ConsoleUI {
	return &ConsoleUI{lang: lang, in: bufio.NewReader(in), out: out}
}

func (u *ConsoleUI) text(key string, args ...any) string {
	s := i18n.T(u.lang, key)
	if len(args) > 0 {
		s = fmt.Sprintf(s, args...)
	}
	return s
}

// Say prints the text for key, formatted with args, on its own line.
func (u *ConsoleUI) Say(key string, args ...any) {
	fmt.Fprintln(u.out, u.text(key, args...))
}

// ShowCode shows the code to read out. Every code after the first follows a
// failed attempt, so it is introduced as a new code.
func (u *ConsoleUI) ShowCode(code string) {
	title := "code_title"
	if u.codes > 0 {
		title = "wrong_code"
	}
	u.codes++
	fmt.Fprintf(u.out, "\n%s\n\n    %s\n\n%s\n", u.text(title), code, u.text("code_hint"))
}

// AskAllow asks the helpee whether supporter may connect and waits for a
// line on stdin. J (German only) or Y means yes; anything else, including
// end of input, means no.
func (u *ConsoleUI) AskAllow(supporter string, mode proto.Mode) bool {
	modeKey := "mode_supervised"
	if mode == proto.ModeAuto {
		modeKey = "mode_auto"
	}
	fmt.Fprintf(u.out, "\n%s ", u.text("allow_q", printable(supporter), u.text(modeKey)))
	line, _ := u.in.ReadString('\n')
	switch strings.TrimSpace(line) {
	case "Y", "y":
		return true
	case "J", "j":
		return u.lang == "de"
	}
	return false
}

// Activity logs what happened, with the time. The session ending is shown by
// Ended, so ActEnded prints nothing.
func (u *ConsoleUI) Activity(kind ActivityKind, detail string) {
	var key string
	switch kind {
	case ActConnected:
		key = "connected"
	case ActRanReadOnly:
		key = "act_readonly"
	case ActRanChange:
		key = "act_change"
	case ActApprovalAsked:
		key = "act_approval"
	default:
		return
	}
	fmt.Fprintf(u.out, "%s  %s\n", time.Now().Format("15:04"), u.text(key, printable(detail)))
}

// Ended tells the helpee the session is over.
func (u *ConsoleUI) Ended(reason string) {
	u.ended = true
	fmt.Fprintf(u.out, "\n%s\n", u.text("ended"))
}

// HasEnded reports whether Ended has been called.
func (u *ConsoleUI) HasEnded() bool { return u.ended }

// WaitEnter asks the helpee to press Enter and waits for it, so the last
// message stays readable before the window closes.
func (u *ConsoleUI) WaitEnter() {
	fmt.Fprintf(u.out, "\n%s\n", u.text("press_enter"))
	u.in.ReadString('\n')
}

// printable drops control characters (escape sequences, carriage returns)
// from text the supporter controls, so it can't rewrite the console.
func printable(s string) string {
	return strings.Map(func(r rune) rune {
		if unicode.IsControl(r) {
			return -1
		}
		return r
	}, s)
}

// cpUTF8 is the UTF-8 console code page.
const cpUTF8 = 65001

// SetupConsole switches the console output to UTF-8 so umlauts print
// correctly, and returns a function that restores the previous code page.
func SetupConsole() (restore func()) {
	old, err := windows.GetConsoleOutputCP()
	if err != nil || windows.SetConsoleOutputCP(cpUTF8) != nil {
		return func() {}
	}
	return func() { windows.SetConsoleOutputCP(old) }
}

// IsElevated reports whether this process runs with administrator rights.
func IsElevated() bool {
	return windows.GetCurrentProcessToken().IsElevated()
}

// RelaunchElevated starts this program again with administrator rights and
// the given arguments, which shows one UAC prompt. It returns
// windows.ERROR_CANCELLED if the user declines.
func RelaunchElevated(args []string) error {
	exe, err := os.Executable()
	if err != nil {
		return err
	}
	verb, err := windows.UTF16PtrFromString("runas")
	if err != nil {
		return err
	}
	file, err := windows.UTF16PtrFromString(exe)
	if err != nil {
		return err
	}
	params, err := windows.UTF16PtrFromString(windows.ComposeCommandLine(args))
	if err != nil {
		return err
	}
	var cwd *uint16
	if wd, err := os.Getwd(); err == nil {
		cwd, _ = windows.UTF16PtrFromString(wd)
	}
	return windows.ShellExecute(0, verb, file, params, cwd, windows.SW_SHOWNORMAL)
}

// HostInfo describes this PC for the hello message: computer name,
// DOMAIN\user of the account running the helper, Windows version
// (e.g. "10.0.19045") and the helpee's language.
func HostInfo(lang string) proto.Hello {
	host, _ := os.Hostname()
	var account string
	if u, err := user.Current(); err == nil {
		account = u.Username // DOMAIN\user on Windows
	}
	v := windows.RtlGetVersion()
	return proto.Hello{
		Computer:  host,
		User:      account,
		OSVersion: fmt.Sprintf("%d.%d.%d", v.MajorVersion, v.MinorVersion, v.BuildNumber),
		Lang:      lang,
	}
}
