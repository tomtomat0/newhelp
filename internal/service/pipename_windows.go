package service

import (
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"strconv"
	"strings"
	"sync"

	"golang.org/x/sys/windows"
	"golang.org/x/sys/windows/registry"
)

// Session pipe names. Pipe names are global across sessions and any user
// may create a new one, so a fixed name per session could be taken by
// another user before the session exists (the part would then refuse that
// server and the client would see no tray icon and could not turn off).
// Each time the service serves a session's pipe it therefore makes up a
// name nobody can guess, `\\.\pipe\RemoteHelp.<session ID>.<32 random hex>`,
// makes its first instance (FILE_FLAG_FIRST_PIPE_INSTANCE: never joining an
// instance someone else made), and only then publishes it. The part gets
// the name on its command line (`agent --pipe NAME`, set by the service with
// CreateProcessAsUser); `agent --turn-off`, started from the Start menu,
// reads it from the published directory (PipeDirectory): a registry key
// only SYSTEM and Administrators may change and Users may read. If the
// first instance of a name can't be made, a new name is made up.

// ErrNoPipe is PipeDirectory.Lookup's error when no pipe is published for
// the session.
var ErrNoPipe = errors.New("service: no pipe is published for this session")

const pipePrefix = `\\.\pipe\RemoteHelp.`

// NewPipeName makes up a pipe name for session sessionID: 128 random bits.
func NewPipeName(sessionID uint32) (string, error) {
	var b [16]byte
	if _, err := rand.Read(b[:]); err != nil {
		return "", err
	}
	return pipePrefix + strconv.FormatUint(uint64(sessionID), 10) + "." + hex.EncodeToString(b[:]), nil
}

// ValidPipeName reports whether name is a pipe name NewPipeName could have
// made for session sessionID.
func ValidPipeName(sessionID uint32, name string) bool {
	rest, ok := strings.CutPrefix(name, pipePrefix+strconv.FormatUint(uint64(sessionID), 10)+".")
	if !ok || len(rest) != 32 {
		return false
	}
	for _, c := range rest {
		if !(c >= '0' && c <= '9' || c >= 'a' && c <= 'f') {
			return false
		}
	}
	return true
}

// PipeDirectory is where the service publishes the names of the session
// pipes it serves, for `agent --turn-off`: only SYSTEM (and
// Administrators) may write it, every user may read it.
type PipeDirectory interface {
	// Publish makes name session sessionID's pipe.
	Publish(sessionID uint32, name string) error
	// Unpublish removes session sessionID's pipe if it is still name.
	Unpublish(sessionID uint32, name string) error
	// Clear removes every published name (the service starts or stops).
	Clear() error
	// Lookup returns session sessionID's pipe; ErrNoPipe if none.
	Lookup(sessionID uint32) (string, error)
}

// PipesKeySDDL is the access of the published directory's registry key:
// full control for SYSTEM and Administrators, read for Users.
const PipesKeySDDL = "D:P(A;OICI;KA;;;SY)(A;OICI;KA;;;BA)(A;OICI;KR;;;BU)"

// RegistryPipes is the PipeDirectory in the registry: under Root\Path, one
// REG_SZ value per session, named by its ID. Publish makes the key with
// access SDDL (and sets it again on a key that is there); Clear deletes the
// key, and its parent if that is then empty.
type RegistryPipes struct {
	Root registry.Key
	Path string
	SDDL string
}

// PipeRegistry is the production directory: HKLM\SOFTWARE\RemoteHelp\Pipes
// (the 64-bit view), with PipesKeySDDL.
func PipeRegistry() *RegistryPipes {
	return &RegistryPipes{Root: registry.LOCAL_MACHINE, Path: `SOFTWARE\RemoteHelp\Pipes`, SDDL: PipesKeySDDL}
}

func valueName(sessionID uint32) string { return strconv.FormatUint(uint64(sessionID), 10) }

func (r *RegistryPipes) Publish(sessionID uint32, name string) error {
	sd, err := windows.SecurityDescriptorFromString(r.SDDL)
	if err != nil {
		return err
	}
	dacl, _, err := sd.DACL()
	if err != nil {
		return err
	}
	k, _, err := registry.CreateKey(r.Root, r.Path, registry.SET_VALUE|registry.QUERY_VALUE|registry.WOW64_64KEY|windows.WRITE_DAC)
	if err != nil {
		return fmt.Errorf("service: pipe directory: %w", err)
	}
	defer k.Close()
	// Set every time: the key's access is what makes the name trustworthy.
	if err := windows.SetSecurityInfo(windows.Handle(k), windows.SE_REGISTRY_KEY,
		windows.DACL_SECURITY_INFORMATION|windows.PROTECTED_DACL_SECURITY_INFORMATION, nil, nil, dacl, nil); err != nil {
		return fmt.Errorf("service: pipe directory access: %w", err)
	}
	return k.SetStringValue(valueName(sessionID), name)
}

func (r *RegistryPipes) Unpublish(sessionID uint32, name string) error {
	k, err := registry.OpenKey(r.Root, r.Path, registry.SET_VALUE|registry.QUERY_VALUE|registry.WOW64_64KEY)
	if errors.Is(err, registry.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	defer k.Close()
	cur, _, err := k.GetStringValue(valueName(sessionID))
	if errors.Is(err, registry.ErrNotExist) || (err == nil && cur != name) {
		return nil
	}
	if err != nil {
		return err
	}
	return k.DeleteValue(valueName(sessionID))
}

func (r *RegistryPipes) Clear() error {
	err := registry.DeleteKey(r.Root, r.Path)
	if err != nil && !errors.Is(err, registry.ErrNotExist) {
		return err
	}
	if i := strings.LastIndexByte(r.Path, '\\'); i > 0 {
		registry.DeleteKey(r.Root, r.Path[:i]) // fails while it holds anything else: fine
	}
	return nil
}

func (r *RegistryPipes) Lookup(sessionID uint32) (string, error) {
	k, err := registry.OpenKey(r.Root, r.Path, registry.QUERY_VALUE|registry.WOW64_64KEY)
	if errors.Is(err, registry.ErrNotExist) {
		return "", ErrNoPipe
	}
	if err != nil {
		return "", fmt.Errorf("service: pipe directory: %w", err)
	}
	defer k.Close()
	name, _, err := k.GetStringValue(valueName(sessionID))
	if errors.Is(err, registry.ErrNotExist) {
		return "", ErrNoPipe
	}
	if err != nil {
		return "", fmt.Errorf("service: pipe directory: %w", err)
	}
	if !ValidPipeName(sessionID, name) {
		return "", fmt.Errorf("service: pipe directory: %q is not a pipe name of session %d", name, sessionID)
	}
	return name, nil
}

// PipeTable is the service shell's names of the session pipes: the name
// each session's pipe is (to be) served under, for the launcher, published
// through a PipeDirectory once the pipe is made. Its methods may be called
// from any goroutine.
type PipeTable struct {
	dir  PipeDirectory
	logf func(format string, args ...any)

	mu    sync.Mutex
	names map[uint32]string
}

// NewPipeTable returns an empty table publishing through dir.
func NewPipeTable(dir PipeDirectory) *PipeTable {
	return &PipeTable{dir: dir, names: map[uint32]string{}, logf: func(string, ...any) {}}
}

// Name is session sessionID's pipe name, for the part's command line.
func (t *PipeTable) Name(sessionID uint32) (string, bool) {
	t.mu.Lock()
	defer t.mu.Unlock()
	n, ok := t.names[sessionID]
	return n, ok
}

// fresh makes up a new name for session sessionID and returns it.
func (t *PipeTable) fresh(sessionID uint32) (string, error) {
	name, err := NewPipeName(sessionID)
	if err != nil {
		return "", err
	}
	t.mu.Lock()
	t.names[sessionID] = name
	t.mu.Unlock()
	return name, nil
}

// current is session sessionID's name, made up if it has none.
func (t *PipeTable) current(sessionID uint32) (string, error) {
	if n, ok := t.Name(sessionID); ok {
		return n, nil
	}
	return t.fresh(sessionID)
}

// publish publishes name for session sessionID, if it is still its name.
// The lock is held across the directory call, so a withdraw of the same
// name cannot overtake it.
func (t *PipeTable) publish(sessionID uint32, name string) {
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.names[sessionID] != name {
		return
	}
	if err := t.dir.Publish(sessionID, name); err != nil {
		t.logf("pipe of session %d: publish: %v", sessionID, err)
	}
}

// withdraw forgets name for session sessionID (if it is still its name)
// and unpublishes it.
func (t *PipeTable) withdraw(sessionID uint32, name string) {
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.names[sessionID] == name {
		delete(t.names, sessionID)
	}
	if err := t.dir.Unpublish(sessionID, name); err != nil {
		t.logf("pipe of session %d: unpublish: %v", sessionID, err)
	}
}

// clear forgets and unpublishes every name.
func (t *PipeTable) clear() {
	t.mu.Lock()
	defer t.mu.Unlock()
	clear(t.names)
	if err := t.dir.Clear(); err != nil {
		t.logf("pipe directory: clear: %v", err)
	}
}

// namer is session sessionID's pipeNamer from t.
func (t *PipeTable) namer(sessionID uint32) pipeNamer {
	return pipeNamer{
		first: func() (string, error) { return t.current(sessionID) },
		taken: func(name string) (string, error) {
			t.withdraw(sessionID, name)
			return t.fresh(sessionID)
		},
		ready: func(name string) { t.publish(sessionID, name) },
		gone:  func(name string) { t.withdraw(sessionID, name) },
	}
}
