package service

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"

	"github.com/tomtomat0/newhelp/internal/link"
	"github.com/tomtomat0/newhelp/internal/transport"
)

// The named pipe between the service and the session part (plan Decision
// 8): one per session, under a name nobody can guess that the service makes
// up each time it serves the session (`\.\pipe\RemoteHelp.<session
// ID>.<32 random hex>`, see pipename_windows.go), byte mode, frames of
// link.MaxFrame at most (transport.FromStream). The handles are overlapped
// and wrapped with os.NewFile, so they go through the Go runtime's poller:
// closing a connection ends a read or write waiting on it.
//
// The service accepts a client only if the client process is in the
// session and runs the installed helper.exe (checkClient); the part accepts
// the server only if it is the RemoteHelp service's process (DialPipe).
// The first instance is made with FILE_FLAG_FIRST_PIPE_INSTANCE, so the
// service never joins a pipe someone else made; if that fails, a session
// pipe gets a new name (after 30 s). Only SYSTEM may add instances.

// ErrWrongServer is DialPipe's error when the pipe's server is not the
// process it should be (someone else holds the name).
var ErrWrongServer = errors.New("service: the pipe's server is not the RemoteHelp service")

// errWrongClient is checkClient's error for a client that is not the
// session's part.
var errWrongClient = errors.New("service: pipe client is not the session part")

const (
	// pipeRetry is how often ServePipes tries again to make the pipe when
	// the name is taken.
	pipeRetry = 30 * time.Second
	// pipeBuffer is the pipe's buffer size each way.
	pipeBuffer = 64 << 10
	// dialRetry is how often DialPipe tries again while the pipe is not
	// there or all its instances are busy.
	dialRetry = 100 * time.Millisecond
)

// PipeSDDL is the pipe's access: full control for SYSTEM, read and write
// for the session's user (FILE_GENERIC_READ|FILE_GENERIC_WRITE without
// FILE_CREATE_PIPE_INSTANCE, so the user can't add instances of the
// service's pipe), nobody else.
func PipeSDDL(userSID string) string {
	return "D:P(A;;GA;;;SY)(A;;0x12019b;;;" + userSID + ")"
}

// ClientCheck is who may connect to a session's pipe: a process in session
// Session running the program Image (the installed helper.exe).
type ClientCheck struct {
	Session uint32
	Image   string
}

// pipeOpts are servePipes' timings and diagnostic log.
type pipeOpts struct {
	retry     time.Duration // the name is taken: try again after this
	closeWait time.Duration // on stop, connections get this long to close
	logf      func(format string, args ...any)
}

// pipeNamer names the pipe servePipes serves: first is the name to start
// with; taken is called when the first instance of name can't be made
// (someone holds it, or it failed) and returns the name to try next, after
// the retry wait; ready is called once the first instance of name is made
// (clients may be told the name now) and gone when name is no longer served.
type pipeNamer struct {
	first func() (string, error)
	taken func(name string) (string, error)
	ready func(name string)
	gone  func(name string)
}

// fixedPipe is the pipeNamer of the one name name, tried again when taken.
func fixedPipe(name string) pipeNamer {
	return pipeNamer{
		first: func() (string, error) { return name, nil },
		taken: func(string) (string, error) { return name, nil },
		ready: func(string) {},
		gone:  func(string) {},
	}
}

// ServePipes serves the pipe name (made with the access sddl) until ctx
// ends: there is always one instance listening, and each client that
// passes check is handed to serve on a goroutine of its own. serve owns the
// connection and must close it, also when ctx ends; ServePipes returns once
// every connection is closed (closing those still open closeWait after ctx
// ended). The first instance is made with FILE_FLAG_FIRST_PIPE_INSTANCE: if
// the name is taken, ServePipes tries again every 30 s. It returns ctx's
// error, or at once an error for a bad sddl.
func ServePipes(ctx context.Context, name, sddl string, check ClientCheck, serve func(transport.MsgConn)) error {
	return servePipes(ctx, fixedPipe(name), sddl, check, serve, pipeOpts{retry: pipeRetry, closeWait: partGrace})
}

// ServeSessionPipe serves session sessionID's pipe as ServePipes does, under
// a name from names (made up, not guessable, published once its first
// instance is made, and made up anew if that fails).
func ServeSessionPipe(ctx context.Context, names *PipeTable, sessionID uint32, sddl string, check ClientCheck, serve func(transport.MsgConn)) error {
	return servePipes(ctx, names.namer(sessionID), sddl, check, serve, pipeOpts{retry: pipeRetry, closeWait: partGrace})
}

func servePipes(ctx context.Context, n pipeNamer, sddl string, check ClientCheck, serve func(transport.MsgConn), o pipeOpts) error {
	sd, err := windows.SecurityDescriptorFromString(sddl)
	if err != nil {
		return fmt.Errorf("service: pipe access %q: %w", sddl, err)
	}
	logf := o.logf
	if logf == nil {
		logf = func(string, ...any) {}
	}
	name, err := n.first()
	if err != nil {
		return fmt.Errorf("service: pipe name: %w", err)
	}
	defer func() { n.gone(name) }()

	var (
		mu    sync.Mutex
		live  = map[*pipeConn]bool{} // handed to serve, not closed yet
		owned int                    // our instances: listening and live
		gone  = sync.NewCond(&mu)
	)
	defer func() {
		// Wait for serve to close its connections, then close the rest.
		mu.Lock()
		defer mu.Unlock()
		if len(live) > 0 {
			t := time.AfterFunc(o.closeWait, func() {
				mu.Lock()
				cs := make([]*pipeConn, 0, len(live))
				for c := range live {
					cs = append(cs, c)
				}
				mu.Unlock()
				for _, c := range cs {
					c.Close()
				}
			})
			defer t.Stop()
		}
		for len(live) > 0 {
			gone.Wait()
		}
	}()

	var next windows.Handle // the listening instance, 0 if none
	for {
		if next == 0 {
			mu.Lock()
			first := owned == 0
			mu.Unlock()
			h, err := createPipe(name, sd, first)
			if err != nil {
				logf("pipe %s: %v; trying again in %v", name, err, o.retry)
				select {
				case <-ctx.Done():
					return ctx.Err()
				case <-time.After(o.retry):
				}
				if first {
					// Never join an instance someone else made: (with a
					// session namer) a new name.
					if nn, err := n.taken(name); err == nil {
						name = nn
					}
				}
				continue
			}
			mu.Lock()
			owned++
			mu.Unlock()
			next = h
			if first {
				n.ready(name)
			}
		}
		h := next
		next = 0
		drop := func() {
			windows.CloseHandle(h)
			mu.Lock()
			owned--
			mu.Unlock()
		}
		if err := connectPipe(ctx, h); err != nil {
			drop()
			if ctx.Err() != nil {
				return ctx.Err()
			}
			continue // the client went away again
		}
		// Keep one instance listening before this one is handed on.
		if n, err := createPipe(name, sd, false); err == nil {
			mu.Lock()
			owned++
			mu.Unlock()
			next = n
		}
		if err := checkClient(h, check); err != nil {
			logf("pipe %s: refused a client: %v", name, err)
			drop()
			continue
		}
		f := os.NewFile(uintptr(h), name) // overlapped: the runtime poller
		c := &pipeConn{MsgConn: transport.FromStream(f, link.MaxFrame)}
		c.closed = func() {
			mu.Lock()
			delete(live, c)
			owned--
			mu.Unlock()
			gone.Broadcast()
		}
		mu.Lock()
		live[c] = true
		mu.Unlock()
		go serve(c)
	}
}

// pipeConn is a served connection; closed runs once when it is closed.
type pipeConn struct {
	transport.MsgConn
	once   sync.Once
	closed func()
}

func (c *pipeConn) Close() error {
	err := c.MsgConn.Close()
	c.once.Do(c.closed)
	return err
}

// createPipe makes an instance of the pipe name with the access sd:
// overlapped, byte mode, local clients only; first fails if the pipe
// exists already. The handle is not inheritable.
func createPipe(name string, sd *windows.SECURITY_DESCRIPTOR, first bool) (windows.Handle, error) {
	p, err := windows.UTF16PtrFromString(name)
	if err != nil {
		return 0, err
	}
	sa := &windows.SecurityAttributes{SecurityDescriptor: sd}
	sa.Length = uint32(unsafe.Sizeof(*sa))
	flags := uint32(windows.PIPE_ACCESS_DUPLEX | windows.FILE_FLAG_OVERLAPPED)
	if first {
		flags |= windows.FILE_FLAG_FIRST_PIPE_INSTANCE
	}
	mode := uint32(windows.PIPE_TYPE_BYTE | windows.PIPE_READMODE_BYTE | windows.PIPE_WAIT | windows.PIPE_REJECT_REMOTE_CLIENTS)
	h, err := windows.CreateNamedPipe(p, flags, mode, windows.PIPE_UNLIMITED_INSTANCES, pipeBuffer, pipeBuffer, 0, sa)
	if err != nil {
		return 0, err
	}
	return h, nil
}

// connectPipe waits until a client connects to the instance h, or ctx
// ends. h is not with the runtime poller yet (os.NewFile adds it after),
// so the wait is on an event of its own.
func connectPipe(ctx context.Context, h windows.Handle) error {
	ev, err := windows.CreateEvent(nil, 1, 0, nil)
	if err != nil {
		return err
	}
	defer windows.CloseHandle(ev)
	ov := &windows.Overlapped{HEvent: ev}
	var pin runtime.Pinner // the kernel writes to ov until the call is done
	pin.Pin(ov)
	defer pin.Unpin()

	err = windows.ConnectNamedPipe(h, ov)
	switch {
	case err == nil, errors.Is(err, windows.ERROR_PIPE_CONNECTED):
		return ctx.Err()
	case !errors.Is(err, windows.ERROR_IO_PENDING):
		return err
	}
	stop := context.AfterFunc(ctx, func() { windows.CancelIoEx(h, ov) })
	var n uint32
	err = windows.GetOverlappedResult(h, ov, &n, true)
	stop()
	if ctx.Err() != nil {
		return ctx.Err()
	}
	return err
}

// checkClient returns an error unless the client of the connected instance
// h is a process in session c.Session running c.Image.
func checkClient(h windows.Handle, c ClientCheck) error {
	var pid uint32
	if err := windows.GetNamedPipeClientProcessId(h, &pid); err != nil {
		return fmt.Errorf("client process: %w", err)
	}
	var sess uint32
	if err := windows.ProcessIdToSessionId(pid, &sess); err != nil {
		return fmt.Errorf("session of process %d: %w", pid, err)
	}
	if sess != c.Session {
		return fmt.Errorf("%w: process %d is in session %d, not %d", errWrongClient, pid, sess, c.Session)
	}
	img, err := processImage(pid)
	if err != nil {
		return fmt.Errorf("program of process %d: %w", pid, err)
	}
	if !samePath(img, c.Image) {
		return fmt.Errorf("%w: process %d runs %s, not %s", errWrongClient, pid, img, c.Image)
	}
	return nil
}

// processImage is the full path of the program process pid runs.
func processImage(pid uint32) (string, error) {
	p, err := windows.OpenProcess(windows.PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
	if err != nil {
		return "", err
	}
	defer windows.CloseHandle(p)
	buf := make([]uint16, windows.MAX_LONG_PATH)
	n := uint32(len(buf))
	if err := windows.QueryFullProcessImageName(p, 0, &buf[0], &n); err != nil {
		return "", err
	}
	return windows.UTF16ToString(buf[:n]), nil
}

// samePath reports whether a and b name the same path, ignoring case as
// Windows does.
func samePath(a, b string) bool {
	return strings.EqualFold(filepath.Clean(a), filepath.Clean(b))
}

// DialPipe connects to the pipe name, waiting (until ctx ends) while it is
// not there or all its instances are busy, and returns the connection only
// if the pipe's server is the process serverPID names (ServicePID in
// production); otherwise it closes it at once, having sent nothing, with
// ErrWrongServer. The server may only identify the client, not act as it.
func DialPipe(ctx context.Context, name string, serverPID func() (uint32, error)) (transport.MsgConn, error) {
	p, err := windows.UTF16PtrFromString(name)
	if err != nil {
		return nil, err
	}
	var h windows.Handle
	for {
		h, err = windows.CreateFile(p, windows.GENERIC_READ|windows.GENERIC_WRITE, 0, nil, windows.OPEN_EXISTING,
			windows.FILE_FLAG_OVERLAPPED|windows.SECURITY_SQOS_PRESENT|windows.SECURITY_IDENTIFICATION, 0)
		if err == nil {
			break
		}
		if !errors.Is(err, windows.ERROR_FILE_NOT_FOUND) && !errors.Is(err, windows.ERROR_PIPE_BUSY) {
			return nil, fmt.Errorf("service: open %s: %w", name, err)
		}
		select {
		case <-ctx.Done():
			return nil, ctx.Err()
		case <-time.After(dialRetry):
		}
	}
	if err := checkServer(h, serverPID); err != nil {
		windows.CloseHandle(h)
		return nil, err
	}
	f := os.NewFile(uintptr(h), name) // overlapped: the runtime poller
	return transport.FromStream(f, link.MaxFrame), nil
}

// checkServer returns an error unless the server of the pipe h is the
// process serverPID names.
func checkServer(h windows.Handle, serverPID func() (uint32, error)) error {
	var pid uint32
	if err := windows.GetNamedPipeServerProcessId(h, &pid); err != nil {
		return fmt.Errorf("service: pipe server process: %w", err)
	}
	want, err := serverPID()
	if err != nil {
		return fmt.Errorf("service: %w", err)
	}
	if pid != want {
		return fmt.Errorf("%w (process %d, not %d)", ErrWrongServer, pid, want)
	}
	return nil
}
