package helper

import (
	"bufio"
	"context"
	"fmt"
	"io"
	"os"
	"os/user"
	"strings"
	"time"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/i18n"
	"github.com/tomtomat0/newhelp/internal/proto"
)

// ConsoleUI is the helpee's console window: it shows the code, asks whether
// to allow the supporter and keeps a plain-language activity log, in German
// or English. It implements UI.
type ConsoleUI struct {
	lang  string
	in    io.Reader
	out   io.Writer
	codes int        // codes shown so far
	ended bool       // Ended has been called
	mode  proto.Mode // the session's mode, once asked
	// flushInput discards keys typed before a question, so an Enter pressed
	// while the code was shown can't answer it; nil does nothing.
	flushInput func()
}

// NewConsoleUI returns a ConsoleUI on stdin and stdout in lang ("de" or "en").
func NewConsoleUI(lang string) *ConsoleUI {
	u := newConsoleUI(lang, os.Stdin, os.Stdout)
	u.flushInput = func() { windows.FlushConsoleInputBuffer(windows.Handle(os.Stdin.Fd())) }
	return u
}

func newConsoleUI(lang string, in io.Reader, out io.Writer) *ConsoleUI {
	return &ConsoleUI{lang: lang, in: in, out: out}
}

// freshInput discards what was typed so far and returns a new reader for
// what is typed next.
func (u *ConsoleUI) freshInput() *bufio.Reader {
	if u.flushInput != nil {
		u.flushInput()
	}
	return bufio.NewReader(u.in)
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
// line on stdin, ignoring anything typed before the question. Answers are
// trimmed and case-insensitive: y or yes allows and n or no denies, and in
// German also j or ja and nein. Any other answer, including an empty line,
// asks again; end of input denies, and so does ctx ending (which also tells
// the helpee the session has ended).
func (u *ConsoleUI) AskAllow(ctx context.Context, supporter string, mode proto.Mode) bool {
	u.mode = mode
	in := u.freshInput()
	type readLine struct {
		line string
		err  error
	}
	for {
		fmt.Fprintf(u.out, "\n%s ", u.text("allow_q", supporterName(supporter), modeText(u.lang, mode)))
		// Each line is read on its own goroutine so ctx can end the question;
		// a read left waiting goes on until the process exits, like
		// WaitRetry's, and what it reads is dropped.
		got := make(chan readLine, 1)
		go func() {
			line, err := in.ReadString('\n')
			got <- readLine{line, err}
		}()
		select {
		case l := <-got:
			if allow, ok := u.answer(l.line); ok {
				return allow
			}
			if l.err != nil {
				return false
			}
		case <-ctx.Done():
			// The supporter left, or the helper is closing: say so rather
			// than leave the question on screen.
			fmt.Fprintf(u.out, "\n%s\n", u.text("ended"))
			return false
		}
	}
}

// ScreenViewOn reports false: the console has no screen view.
func (u *ConsoleUI) ScreenViewOn() bool { return false }

// AskScreenView returns false without asking: the console has no screen view.
func (u *ConsoleUI) AskScreenView(ctx context.Context, supporter, note string) bool { return false }

// answer interprets an answer to the Allow question; ok is false if it is
// neither yes nor no.
func (u *ConsoleUI) answer(line string) (allow, ok bool) {
	switch strings.ToLower(strings.TrimSpace(line)) {
	case "y", "yes":
		return true, true
	case "n", "no":
		return false, true
	case "j", "ja":
		return true, u.lang == "de"
	case "nein":
		return false, u.lang == "de"
	}
	return false, false
}

// Activity logs what happened, with the time. The session ending is shown by
// Ended, so ActEnded prints nothing. The console has no End session button,
// so the connected line says to close the window.
func (u *ConsoleUI) Activity(kind ActivityKind, detail string) {
	line, ok := activityText(u.lang, u.mode, kind, detail)
	if kind == ActConnected {
		line = u.text("connected_console", supporterName(detail))
	}
	if !ok {
		return
	}
	fmt.Fprintf(u.out, "%s  %s\n", time.Now().Format("15:04"), line)
}

// ModeChanged notes the session's new mode, for the activity lines after it;
// the line saying so comes with Activity(ActModeSupervised).
func (u *ConsoleUI) ModeChanged(mode proto.Mode) { u.mode = mode }

// Ended tells the helpee the session is over.
func (u *ConsoleUI) Ended(reason string) {
	u.ended = true
	fmt.Fprintf(u.out, "\n%s\n", u.text("ended"))
}

// HasEnded reports whether Ended has been called.
func (u *ConsoleUI) HasEnded() bool { return u.ended }

// WaitEnter asks the helpee to press Enter and waits for it (ignoring keys
// pressed before), so the last message stays readable before the window
// closes.
func (u *ConsoleUI) WaitEnter() {
	fmt.Fprintf(u.out, "\n%s\n", u.text("press_enter"))
	u.freshInput().ReadString('\n')
}

// WaitRetry tells the helpee that several connection attempts failed and
// waits until they press Enter for a new code (ignoring keys pressed before).
// It returns an error at the end of input or when ctx ends. It is
// Deps.WaitRetry.
func (u *ConsoleUI) WaitRetry(ctx context.Context) error {
	fmt.Fprintf(u.out, "\n%s\n", u.text("retry_wait"))
	in := u.freshInput()
	done := make(chan error, 1)
	go func() {
		_, err := in.ReadString('\n')
		done <- err
	}()
	select {
	case err := <-done:
		return err
	case <-ctx.Done():
		return ctx.Err() // the read goes on until the process exits
	}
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
