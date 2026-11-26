package supporter

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"time"

	"github.com/tomtomat0/newhelp/internal/proto"
	"github.com/tomtomat0/newhelp/internal/secure"
)

// Ops in the audit log.
const (
	opRun           = "run"
	opReadFile      = "read_file"
	opListDir       = "list_dir"
	opWriteFile     = "write_file"
	opScreenshot    = "screenshot"
	opSystemInfo    = "system_info"
	opAskScreenView = "ask_screen_view"
	opPair          = "pair"
	// opUnregisterOld is the audit line of a pairing removing the old ID of
	// the PC it replaced at the relay.
	opUnregisterOld = "unregister_old"
	outcomeRemoved  = "removed"
)

// errUnknownType is a helper's answer to a request it does not know, such
// as a helper from before M3a to pair_request.
var errUnknownType = errors.New("helper: " + msgUnknownType)

const msgUnknownType = "unknown message type"

// maxWriteBytes is the most a write_file may write; the helper has the same
// limit.
const maxWriteBytes = 2 << 20

// Run runs script on the helpee's PC. If the helper asks for approval, the
// supporter is asked once; ErrApprovalDeclined if they decline. note says in
// plain words what the script is for; the helpee's activity list shows it.
// Requests on one session are serialised. Every request returns
// ErrSessionEnded if the session ends first, and an error carrying the
// helper's message if the helper reports one.
func (s *Session) Run(ctx context.Context, script string, timeout time.Duration, note string) (proto.Result, error) {
	run := proto.Run{Script: script, TimeoutSec: timeoutSec(timeout), Note: note}
	rec := auditRecord{Op: opRun, run: &runAudit{Script: script}}
	res, err := exchange[proto.Result](ctx, s, request{
		typ: proto.TRun, body: run, reply: proto.TResult,
		approval: func() Approval { return Approval{Action: ActionRun, Body: script, Note: note} },
		approved: func() any {
			run.ApprovedSHA256 = proto.ScriptHash(script)
			return run
		},
	}, &rec)
	if err == nil {
		rec.run.ExitCode, rec.run.TimedOut = &res.ExitCode, res.TimedOut
	}
	s.audit(rec, err)
	return res, err
}

// ReadFile returns up to maxBytes of the file at path on the helpee's PC,
// starting at offset; maxBytes 0 means as much as the helper sends at once.
func (s *Session) ReadFile(ctx context.Context, path string, offset int64, maxBytes int, note string) (proto.FileData, error) {
	rec := auditRecord{Op: opReadFile, Path: path}
	fd, err := exchange[proto.FileData](ctx, s, request{
		typ: proto.TReadFile, body: proto.ReadFile{Path: path, Offset: offset, MaxBytes: maxBytes, Note: note}, reply: proto.TFileData,
		need: proto.CapFiles,
	}, &rec)
	if err == nil {
		rec.Bytes = new(int64(len(fd.Data)))
	}
	s.audit(rec, err)
	return fd, err
}

// ListDir lists the folder at path on the helpee's PC.
func (s *Session) ListDir(ctx context.Context, path, note string) (proto.DirList, error) {
	rec := auditRecord{Op: opListDir, Path: path}
	dl, err := exchange[proto.DirList](ctx, s, request{
		typ: proto.TListDir, body: proto.ListDir{Path: path, Note: note}, reply: proto.TDirList,
		need: proto.CapFiles,
	}, &rec)
	s.audit(rec, err)
	return dl, err
}

// WriteFile replaces the file at path on the helpee's PC with data. In
// Supervised mode the supporter is asked first; ErrApprovalDeclined if they
// decline.
func (s *Session) WriteFile(ctx context.Context, path string, data []byte, note string) (proto.Written, error) {
	w := proto.WriteFile{Path: path, Data: data, Note: note}
	rec := auditRecord{Op: opWriteFile, Path: path, Bytes: new(int64(len(data))), Approval: approvalNotNeeded}
	if len(data) > maxWriteBytes {
		// The helper refuses it too; this saves sending it.
		err := fmt.Errorf("data is %d bytes; write_file writes at most 2 MiB (%d bytes)", len(data), maxWriteBytes)
		s.audit(rec, err)
		return proto.Written{}, err
	}
	written, err := exchange[proto.Written](ctx, s, request{
		typ: proto.TWriteFile, body: w, reply: proto.TWritten, need: proto.CapFiles,
		approval: func() Approval {
			return Approval{Action: ActionWrite, Path: path, Body: writeApprovalBody(data), Note: note}
		},
		approved: func() any {
			// The helper binds the approval to the path exactly as sent.
			w.ApprovedSHA256 = proto.WriteHash(path, data)
			return w
		},
	}, &rec)
	s.audit(rec, err)
	return written, err
}

// Screenshot returns a picture of the helpee's screen, or ErrScreenViewOff
// if the helpee has screen view off.
func (s *Session) Screenshot(ctx context.Context, note string) (proto.Image, error) {
	rec := auditRecord{Op: opScreenshot}
	img, err := exchange[proto.Image](ctx, s, request{
		typ: proto.TScreenshot, body: proto.Screenshot{Note: note}, reply: proto.TImage,
		need: proto.CapScreenshot,
	}, &rec)
	if err == nil {
		rec.Bytes = new(int64(len(img.Data)))
	}
	s.audit(rec, err)
	return img, err
}

// SystemInfo returns the helper's JSON object describing the helpee's PC.
func (s *Session) SystemInfo(ctx context.Context, note string) (json.RawMessage, error) {
	rec := auditRecord{Op: opSystemInfo}
	info, err := exchange[proto.SysInfo](ctx, s, request{
		typ: proto.TSystemInfo, body: proto.SystemInfo{Note: note}, reply: proto.TSysInfo,
		need: proto.CapSystemInfo,
	}, &rec)
	if err == nil {
		rec.Bytes = new(int64(len(info.Info)))
	}
	s.audit(rec, err)
	return info.Info, err
}

// AskScreenView asks the helpee to switch screen view on and reports whether
// it is on. It waits for the helpee's answer.
func (s *Session) AskScreenView(ctx context.Context, note string) (bool, error) {
	rec := auditRecord{Op: opAskScreenView}
	sv, err := exchange[proto.ScreenView](ctx, s, request{
		typ: proto.TAskScreenView, body: proto.AskScreenView{Note: note}, reply: proto.TScreenView,
		need: proto.CapScreenshot,
	}, &rec)
	s.audit(rec, err)
	return sv.On, err
}

// request describes one request to the helper.
type request struct {
	typ   string // message type
	body  any
	reply string // the message type of a successful reply
	// approval, if set, is what the supporter is asked when the helper
	// replies approval_required (Reason, SessionID and Computer are filled
	// in); approved then gives the body to send again. A request without
	// approval must not need one.
	approval func() Approval
	approved func() any
	// need is the capability the helper must list for the request (see
	// Session.need); "" for none.
	need string
}

// exchange sends r and decodes the reply as a T. It takes the session's busy
// token for the whole exchange, including the supporter's approval; it
// records the approval in rec.
func exchange[T any](ctx context.Context, s *Session, r request, rec *auditRecord) (T, error) {
	var out T
	if r.need != "" {
		if err := s.need(r.need); err != nil {
			return out, err
		}
	}
	select {
	case s.busy <- struct{}{}:
	case <-s.done:
		return out, s.endedErr()
	case <-ctx.Done():
		return out, ctx.Err()
	}
	release := func() { <-s.busy }
	defer func() { release() }() // request may replace release

	// The request is recorded in the mode it starts in, even if the
	// supporter switches to Supervised meanwhile.
	mode := s.Hello().Mode
	rec.Mode = string(mode)
	s.publish(mode, rec.Op, feedDetail(*rec), outcomeRunning, false)
	rec.Approval = approvalNotNeeded
	env, err := s.request(ctx, r.typ, r.body, &release)
	if err != nil {
		return out, err
	}
	if env.Type == proto.TApprovalRequired && r.approval != nil {
		var ar proto.ApprovalRequired
		json.Unmarshal(env.Body, &ar)
		a := r.approval()
		a.SessionID, a.Computer, a.Reason = s.id, s.Hello().Computer, ar.Reason
		s.publish(mode, rec.Op, feedDetail(*rec), outcomeWaiting, false)
		ok := false
		if ap := s.c.Approver; ap != nil {
			ok, err = s.approve(ctx, ap, a)
			ok = ok && err == nil
		}
		if !ok {
			rec.Approval = approvalDeclined
			if s.ended() {
				return out, s.endedErr()
			}
			return out, ErrApprovalDeclined
		}
		rec.Approval = approvalGiven
		if err := ctx.Err(); err != nil {
			// The approval came after the call was cancelled: don't send it.
			return out, err
		}
		if env, err = s.request(ctx, r.typ, r.approved(), &release); err != nil {
			return out, err
		}
	}
	switch env.Type {
	case r.reply:
		if err := json.Unmarshal(env.Body, &out); err != nil {
			return out, fmt.Errorf("invalid %s: %w", r.reply, err)
		}
		return out, nil
	case proto.TError:
		switch msg := errorMessage(env); msg {
		case proto.ErrScreenViewOff:
			return out, ErrScreenViewOff
		case proto.ErrStopped:
			return out, ErrStopped
		case msgUnknownType:
			return out, errUnknownType
		default:
			return out, fmt.Errorf("helper: %s", msg)
		}
	default:
		return out, fmt.Errorf("unexpected %q answer to %s", env.Type, r.typ)
	}
}

// approve asks ap to approve a, closing the question (declined) if the
// session ends first: nothing is left to approve then.
func (s *Session) approve(ctx context.Context, ap Approver, a Approval) (bool, error) {
	ctx, cancel := s.whileOpen(ctx)
	defer cancel()
	return ap.Approve(ctx, a)
}

// whileOpen returns a ctx that also ends when the session does, for a
// question to the supporter that is moot then; cancel must be called.
func (s *Session) whileOpen(ctx context.Context) (context.Context, context.CancelFunc) {
	ctx, cancel := context.WithCancel(ctx)
	go func() {
		select {
		case <-s.done:
			cancel()
		case <-ctx.Done():
		}
	}()
	return ctx, cancel
}

// request sends body as a typ message under a new ID and waits for its reply.
// Until the reply arrives, the ID is the session's current request, which
// StopCurrent stops. If ctx ends first (the agent gave up on the call), the
// helper is told to cancel the request, which it ignores if it has finished
// meanwhile; the cancel is recorded in the audit log and the feed. A helper
// without the cancel capability is told nothing. The helper may still be
// working on it, so the next request must not start before its reply
// arrives: *release is replaced so the busy token is handed back only then. A message too large for the channel is an error
// for this request only.
func (s *Session) request(ctx context.Context, typ string, body any, release *func()) (proto.Envelope, error) {
	if s.ended() {
		return proto.Envelope{}, s.endedErr()
	}
	id := s.newID()
	reply := s.wait(id)
	// answered ends the request's time as the current one.
	answered := func() {
		s.mu.Lock()
		if s.current == id {
			s.current = ""
		}
		s.mu.Unlock()
	}
	if err := s.send(typ, id, body); err != nil {
		if errors.Is(err, secure.ErrTooLarge) {
			s.mu.Lock()
			delete(s.waiters, id)
			s.mu.Unlock()
			return proto.Envelope{}, fmt.Errorf("%s request too large to send (a message carries at most %d bytes)", typ, secure.MaxPlaintext)
		}
		s.shutdown(reasonConnectionLost)
		return proto.Envelope{}, s.endedErr()
	}
	// Sent: from now until its reply, StopCurrent stops it. A reply that
	// came already is taken below, after which answered clears it.
	s.mu.Lock()
	s.current = id
	s.mu.Unlock()
	select {
	case env := <-reply:
		answered()
		return env, nil
	case <-s.done:
		answered()
		return proto.Envelope{}, s.endedErr()
	case <-ctx.Done():
		free := *release
		*release = func() {}
		mode := s.Hello().Mode
		canCancel := s.need(proto.CapCancel) == nil
		go func() {
			// Not the caller's ctx: it has ended. A failed send means the
			// connection is gone, which ends the session.
			if canCancel {
				if err := s.send(proto.TCancel, id, nil); err != nil {
					s.shutdown(reasonConnectionLost)
					s.control(opCancel, id, "", mode, s.endedErr())
				} else {
					s.control(opCancel, id, outcomeCancelSent, mode, nil)
				}
			}
			select {
			case <-reply:
			case <-s.done:
			}
			answered()
			free()
		}()
		return proto.Envelope{}, ctx.Err()
	}
}
