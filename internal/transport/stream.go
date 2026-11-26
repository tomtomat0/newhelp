package transport

import (
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"sync"
)

// streamConn frames messages on a byte stream (a named pipe): each message
// is a 4-byte big-endian length followed by that many bytes.
type streamConn struct {
	rwc       io.ReadWriteCloser
	max       int
	rmu, wmu  sync.Mutex
	closeOnce sync.Once
	closeErr  error
}

// FromStream makes a MsgConn of rwc, framing each message with a 4-byte
// big-endian length. A frame longer than max fails ReadMessage and closes
// the connection; WriteMessage refuses one without writing. The stream has
// no deadlines of its own, so a ctx that ends during a read or write closes
// the connection (the frame boundary is lost anyway), and the call returns
// ctx's error.
func FromStream(rwc io.ReadWriteCloser, max int) MsgConn {
	return &streamConn{rwc: rwc, max: max}
}

// whileOpen runs op, closing the stream if ctx ends first.
func (s *streamConn) whileOpen(ctx context.Context, op func() error) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	stop := context.AfterFunc(ctx, func() { s.Close() })
	err := op()
	if !stop() {
		// ctx ended: the stream was (or is being) closed under op.
		return ctx.Err()
	}
	return err
}

func (s *streamConn) ReadMessage(ctx context.Context) ([]byte, error) {
	s.rmu.Lock()
	defer s.rmu.Unlock()
	var msg []byte
	err := s.whileOpen(ctx, func() error {
		var hdr [4]byte
		if _, err := io.ReadFull(s.rwc, hdr[:]); err != nil {
			return err // io.EOF at a frame boundary is a clean close
		}
		n := binary.BigEndian.Uint32(hdr[:])
		if uint64(n) > uint64(s.max) {
			s.Close()
			return fmt.Errorf("transport: frame of %d bytes is over the %d byte limit", n, s.max)
		}
		msg = make([]byte, n)
		if _, err := io.ReadFull(s.rwc, msg); err != nil {
			if errors.Is(err, io.EOF) {
				return io.ErrUnexpectedEOF
			}
			return err
		}
		return nil
	})
	if err != nil {
		return nil, err
	}
	return msg, nil
}

func (s *streamConn) WriteMessage(ctx context.Context, b []byte) error {
	if len(b) > s.max {
		return fmt.Errorf("transport: message of %d bytes is over the %d byte limit", len(b), s.max)
	}
	s.wmu.Lock()
	defer s.wmu.Unlock()
	return s.whileOpen(ctx, func() error {
		frame := make([]byte, 4+len(b))
		binary.BigEndian.PutUint32(frame, uint32(len(b)))
		copy(frame[4:], b)
		_, err := s.rwc.Write(frame)
		return err
	})
}

func (s *streamConn) Close() error {
	s.closeOnce.Do(func() { s.closeErr = s.rwc.Close() })
	return s.closeErr
}
