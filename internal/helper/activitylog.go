package helper

import (
	"os"
	"path/filepath"
	"sync"
	"time"
)

// maxActivityLog is how large activity.log may grow before it is moved to
// activity.log.1 (replacing an older one) and started afresh.
const maxActivityLog = 1 << 20

// ActivityLog is the helpee's plain-language activity log on disk: the
// lines the window shows, each with the date and time, in activity.log in
// its folder. It is for the helpee (or someone they trust) to read later
// what was done on the PC. Writing it never fails a session: errors are
// dropped. Its methods are safe for concurrent use; a nil ActivityLog
// writes nothing.
type ActivityLog struct {
	dir string
	max int64            // rotate at this size
	now func() time.Time // the clock, for tests

	mu sync.Mutex
}

// NewActivityLog returns the activity log in dir, which is made when the
// first line is written.
func NewActivityLog(dir string) *ActivityLog {
	return &ActivityLog{dir: dir, max: maxActivityLog, now: time.Now}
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
// would grow past its cap, it is first moved to activity.log.1. Errors are
// ignored.
func (l *ActivityLog) Add(line string) {
	if l == nil {
		return
	}
	l.mu.Lock()
	defer l.mu.Unlock()
	text := l.now().Format("2006-01-02 15:04:05") + "  " + line + "\r\n"
	if err := os.MkdirAll(l.dir, 0o755); err != nil {
		return
	}
	path := filepath.Join(l.dir, "activity.log")
	if fi, err := os.Stat(path); err == nil && fi.Size() > 0 && fi.Size()+int64(len(text)) > l.max {
		os.Rename(path, path+".1") // replaces an older activity.log.1
	}
	f, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_APPEND, 0o644)
	if err != nil {
		return
	}
	defer f.Close()
	f.WriteString(text)
}
