// Package transport defines the message-oriented connection used by every
// RemoteHelp component, with a WebSocket implementation and an in-memory one.
package transport

import (
	"context"
	"io"
	"sync"

	"github.com/coder/websocket"
)

// maxMessageSize is the largest message FromWebSocket will accept.
const maxMessageSize = 8 << 20 // 8 MiB

// MsgConn is a reliable, ordered connection carrying discrete messages.
type MsgConn interface {
	ReadMessage(ctx context.Context) ([]byte, error)
	WriteMessage(ctx context.Context, b []byte) error
	Close() error
}

type wsConn struct{ c *websocket.Conn }

// FromWebSocket wraps c as a MsgConn using binary messages and an 8 MiB read limit.
func FromWebSocket(c *websocket.Conn) MsgConn {
	c.SetReadLimit(maxMessageSize)
	return &wsConn{c: c}
}

func (w *wsConn) ReadMessage(ctx context.Context) ([]byte, error) {
	_, b, err := w.c.Read(ctx)
	if err != nil {
		if websocket.CloseStatus(err) == websocket.StatusNormalClosure {
			return nil, io.EOF
		}
		return nil, err
	}
	return b, nil
}

func (w *wsConn) WriteMessage(ctx context.Context, b []byte) error {
	return w.c.Write(ctx, websocket.MessageBinary, b)
}

func (w *wsConn) Close() error {
	return w.c.Close(websocket.StatusNormalClosure, "")
}

// pipeEnd is one side of an in-memory connection.
type pipeEnd struct {
	in   chan []byte   // messages sent to this end
	out  chan []byte   // messages sent by this end
	done chan struct{} // closed when this end is closed
	peer chan struct{} // closed when the other end is closed
	once sync.Once
}

// Pipe returns an in-memory connected pair. Closing one side makes the other
// side's ReadMessage return io.EOF once already-queued messages are drained.
func Pipe() (MsgConn, MsgConn) {
	ab := make(chan []byte, 64)
	ba := make(chan []byte, 64)
	adone := make(chan struct{})
	bdone := make(chan struct{})
	a := &pipeEnd{in: ba, out: ab, done: adone, peer: bdone}
	b := &pipeEnd{in: ab, out: ba, done: bdone, peer: adone}
	return a, b
}

func (p *pipeEnd) ReadMessage(ctx context.Context) ([]byte, error) {
	// Deliver queued messages before reporting closure.
	select {
	case m := <-p.in:
		return m, nil
	default:
	}
	select {
	case m := <-p.in:
		return m, nil
	case <-p.done:
		return nil, io.ErrClosedPipe
	case <-p.peer:
		select {
		case m := <-p.in:
			return m, nil
		default:
			return nil, io.EOF
		}
	case <-ctx.Done():
		return nil, ctx.Err()
	}
}

func (p *pipeEnd) WriteMessage(ctx context.Context, b []byte) error {
	select {
	case <-p.done:
		return io.ErrClosedPipe
	case <-p.peer:
		return io.ErrClosedPipe
	default:
	}
	msg := append([]byte(nil), b...)
	select {
	case p.out <- msg:
		return nil
	case <-p.done:
		return io.ErrClosedPipe
	case <-p.peer:
		return io.ErrClosedPipe
	case <-ctx.Done():
		return ctx.Err()
	}
}

func (p *pipeEnd) Close() error {
	p.once.Do(func() { close(p.done) })
	return nil
}
