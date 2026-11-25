package helper

import (
	"errors"
	"os"
	"path/filepath"
	"sync"
	"time"
)

const (
	// maxActivityLog is how large activity.log may grow before it is moved
	// to activity.log.1 (replacing an older one) and started afresh.
	maxActivityLog = 1 << 20
	// limitActivityLog is how large activity.log may grow when it cannot be
	// moved: nothing more is written to it after that.
	limitActivityLog = 2 << 20
)

// logDirSDDL is the access the log folder gets: full control for SYSTEM and
// Administrators, inherited by what is in it, and read only for Users. The
// folder sits in %ProgramData%, where every user may create folders, and
// the helper writes it with administrator rights: users must not be able to
// put links in it.
const logDirSDDL = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)"

// Trusted owners of the log folder and files: Administrators and SYSTEM.
const (
	sidAdministrators = "S-1-5-32-544"
	sidSystem         = "S-1-5-18"
)

// errUnsafeLog means the log folder or a log file is not what the helper
// made: a link (junction, symbolic link, hard link), or owned by someone
// other than Administrators or SYSTEM. The log is then off for the run.
var errUnsafeLog = errors.New("activity log: unsafe folder or file")

// ActivityLog is the helpee's plain-language activity log on disk: the
// lines the window shows, each with the date and time, in activity.log in
// its folder. It is for the helpee (or someone they trust) to read later
// what was done on the PC. Writing it never fails a session: errors are
// dropped. Its methods are safe for concurrent use; a nil ActivityLog
// writes nothing.
//
// The helper runs elevated and the folder is in %ProgramData%, which users
// can write to, so it is careful not to be redirected: it makes the folder
// with logDirSDDL, and if the folder is already there it must be a real
// folder owned by Administrators or SYSTEM (its access is then reset to
// logDirSDDL); activity.log and activity.log.1 must not be links, and
// activity.log must be owned by Administrators or SYSTEM. Otherwise nothing
// is logged for the rest of the run.
type ActivityLog struct {
	dir        string
	max, limit int64            // rotate at max; stop writing at limit if rotating fails
	now        func() time.Time // the clock, for tests
	sddl       string           // the folder's access (logDirSDDL; tests add themselves)
	trusted    func(sid string) bool

	mu    sync.Mutex
	ready bool // the folder has been checked
	off   bool // the folder or a file was unsafe: nothing more is logged
}

// NewActivityLog returns the activity log in dir, which is made, inside its
// existing parent, when the first line is written.
func NewActivityLog(dir string) *ActivityLog {
	return &ActivityLog{
		dir: dir, max: maxActivityLog, limit: limitActivityLog, now: time.Now, sddl: logDirSDDL,
		trusted: func(sid string) bool { return sid == sidAdministrators || sid == sidSystem },
	}
}

// ActivityLogDir is where the helper keeps the activity log:
// %ProgramData%\RemoteHelp (C:\ProgramData\RemoteHelp if ProgramData is not
// set). The helper runs elevated, so it may write there.
func ActivityLogDir() string {
	base := os.Getenv("ProgramData")
	if base == "" {
		base = `C:\ProgramData`
	}
	return filepath.Join(base, "RemoteHelp")
}

// Add appends line, after the date and time, to activity.log. If the file
// would grow past its cap, it is first moved to activity.log.1; if that
// fails, lines are still added until the file reaches its limit. Errors are
// ignored; an unsafe folder or file turns the log off for the run.
func (l *ActivityLog) Add(line string) {
	if l == nil {
		return
	}
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.off {
		return
	}
	err := l.add(l.now().Format("2006-01-02 15:04:05") + "  " + line + "\r\n")
	if errors.Is(err, errUnsafeLog) {
		l.off = true
	}
}

func (l *ActivityLog) add(text string) error {
	if !l.ready {
		if err := prepareLogDir(l); err != nil {
			return err
		}
		l.ready = true
	}
	path := filepath.Join(l.dir, "activity.log")
	f, size, err := openLogFile(l, path)
	if err != nil {
		return err
	}
	if size > 0 && size+int64(len(text)) > l.max {
		f.Close()
		f = nil
		old := path + ".1"
		if link, err := isLink(old); err != nil || link {
			return errUnsafeLog
		}
		if err := os.Rename(path, old); err != nil && size+int64(len(text)) > l.limit {
			return err
		}
		if f, _, err = openLogFile(l, path); err != nil {
			return err
		}
	}
	defer f.Close()
	_, err = f.WriteString(text)
	return err
}
