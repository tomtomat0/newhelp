package helper

import (
	"errors"
	"io"
	"sync"
	"sync/atomic"
	"time"
)

const (
	// maxActivityLog is how large activity.log may grow before it is moved
	// to activity.log.1 (replacing an older one) and started afresh.
	maxActivityLog = 1 << 20
	// limitActivityLog is how large activity.log may grow when it cannot be
	// moved: nothing more is written to it after that.
	limitActivityLog = 2 << 20
	// logQueue is how many lines wait for the writer; more are dropped.
	logQueue = 256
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

// Names of the log files in the folder.
const (
	logName    = "activity.log"
	oldLogName = "activity.log.1"
)

// errUnsafeLog means the log folder or a log file is not what the helper
// made: a link (junction, symbolic link, hard link), or owned by someone
// other than Administrators or SYSTEM. The log is then off for the run.
var errUnsafeLog = errors.New("activity log: unsafe folder or file")

// logFile is an open activity.log.
type logFile interface {
	io.WriteCloser
	// rename gives the open file the name name in the same folder,
	// replacing a file of that name.
	rename(name string) error
}

// ActivityLog is the helpee's plain-language activity log on disk: the
// lines the window shows, each with the date and time, in activity.log in
// its folder. It is for the helpee (or someone they trust) to read later
// what was done on the PC. Writing it never fails or holds up a session:
// Add only queues the line for a writer goroutine that does all file work,
// and drops it if the queue is full; errors are dropped. A nil ActivityLog
// writes nothing.
//
// The helper runs elevated and the folder is in %ProgramData%, which users
// can write to, so it is careful not to be redirected: it makes the folder
// with logDirSDDL, and if the folder is already there it must be a real
// folder owned by Administrators or SYSTEM (its access is then reset to
// logDirSDDL). It then keeps the folder open for the whole run, so it
// cannot be renamed, deleted or replaced, and opens and renames the log
// files relative to that handle. activity.log and activity.log.1 must not
// be links, and activity.log must be owned by Administrators or SYSTEM.
// Otherwise nothing is logged for the rest of the run.
type ActivityLog struct {
	dir        string
	max, limit int64            // rotate at max; stop writing at limit if rotating fails
	now        func() time.Time // the clock, for tests
	sddl       string           // the folder's access (logDirSDDL; tests add themselves)
	trusted    func(sid string) bool
	hook       func() // tests: runs in the writer before each line

	lines   chan logItem
	start   sync.Once
	stop    chan struct{} // closed by shutdown
	done    chan struct{} // closed when the writer has stopped
	off     atomic.Bool   // the folder or a file was unsafe: nothing more is logged
	dropped atomic.Int64  // lines dropped because the queue was full

	// The writer's own.
	ready bool    // the folder has been checked and is held open
	dirH  uintptr // the folder's handle (Windows)
}

// logItem is a line for the writer, or (with flushed) a request to say when
// the lines before it are written.
type logItem struct {
	text    string
	flushed chan struct{}
}

// NewActivityLog returns the activity log in dir, which is made, inside its
// existing parent, when the first line is written.
func NewActivityLog(dir string) *ActivityLog {
	return &ActivityLog{
		dir: dir, max: maxActivityLog, limit: limitActivityLog, now: time.Now, sddl: logDirSDDL,
		trusted: func(sid string) bool { return sid == sidAdministrators || sid == sidSystem },
		lines:   make(chan logItem, logQueue),
		stop:    make(chan struct{}),
		done:    make(chan struct{}),
	}
}

// Add queues line, after the date and time, for activity.log and returns at
// once; a line that finds the queue full is dropped (and counted). If the
// file would grow past its cap, it is first moved to activity.log.1; if
// that fails, lines are still added until the file reaches its limit.
func (l *ActivityLog) Add(line string) {
	if l == nil || l.off.Load() {
		return
	}
	l.start.Do(func() { go l.run() })
	select {
	case l.lines <- logItem{text: l.now().Format("2006-01-02 15:04:05") + "  " + line + "\r\n"}:
	default:
		l.dropped.Add(1)
	}
}

// run is the writer: it writes the queued lines until shutdown.
func (l *ActivityLog) run() {
	defer close(l.done)
	for {
		select {
		case it := <-l.lines:
			if l.hook != nil {
				l.hook()
			}
			if it.flushed != nil {
				close(it.flushed)
				continue
			}
			if l.off.Load() {
				continue
			}
			if err := l.write(it.text); errors.Is(err, errUnsafeLog) {
				l.off.Store(true)
				closeLogDir(l)
			}
		case <-l.stop:
			closeLogDir(l)
			return
		}
	}
}

// flush waits until the lines queued so far are written (for tests).
func (l *ActivityLog) flush() {
	l.start.Do(func() { go l.run() })
	done := make(chan struct{})
	l.lines <- logItem{flushed: done}
	<-done
}

// shutdown stops the writer and lets go of the folder (for tests; the
// helper keeps its log until it exits).
func (l *ActivityLog) shutdown() {
	l.start.Do(func() { close(l.done) }) // never started: nothing to wait for
	close(l.stop)
	<-l.done
}

// write appends text to activity.log, moving it to activity.log.1 first if
// it would grow past l.max (writer only).
func (l *ActivityLog) write(text string) error {
	if !l.ready {
		if err := prepareLogDir(l); err != nil {
			return err
		}
		l.ready = true
	}
	f, size, err := openLogFile(l)
	if err != nil {
		return err
	}
	if n := int64(len(text)); size > 0 && size+n > l.max {
		if err := checkNotLink(l, oldLogName); err != nil {
			f.Close()
			return err
		}
		renameErr := f.rename(oldLogName)
		f.Close()
		if renameErr != nil && size+n > l.limit {
			return renameErr
		}
		if f, _, err = openLogFile(l); err != nil {
			return err
		}
	}
	defer f.Close()
	_, err = f.Write([]byte(text))
	return err
}
