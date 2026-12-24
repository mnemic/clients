// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"encoding/binary"
	"net"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	mnemic "mnemic.io/go"
	"mnemic.io/go/internal/kit"
	"mnemic.io/go/internal/mql"
	"mnemic.io/go/protocol"
)

// engine is a loopback server whose statements are commands, for tests of pools, transactions, batches and
// subscriptions. It answers each connection's requests in order, as a server runs them:
//
//	SET …           MqlOk, session state Settings
//	BEGIN …         MqlOk with a transaction identity, session state Transaction
//	COMMIT          MqlOk, or the Conflict error while conflicts remain
//	ROLLBACK        MqlOk
//	CONFLICT        a Conflict error while conflicts remain, otherwise an affected count
//	FAIL            User/COLLECTION_NOT_FOUND
//	HANG            no answer until a CancelRequest, then Cancellation/CANCELLED; HANG END ends the session with a
//	                SessionEnded then, HANG TERMINATE with a SessionTerminated, and HANG and a code answers Transient and it
//	DROP            the connection's end
//	ABORT           the connection reset, so the client's read fails rather than ends
//	FAULT           a Pong no Ping asked for, a frame that faults the client's connection
//	TERMINATE       SessionTerminated, and the connection's end
//	END             SessionEnded with the reason MAINTENANCE, and the connection's end
//	OVERRUN         SessionTerminated and a Pong behind it in one write, a frame the notice puts out of place, and the
//	                connection's end
//	REFUSED         the error refuse names
//	FROM …          a result of three rows of [Id] INT32
//	STREAM          a result's schema and first row, then nothing until a CancelRequest, then Cancellation/CANCELLED
//	PREFIX          a result's schema and first row, then nothing until a CancelRequest, then the result's end
//	ROWSCONFLICT    a result's schema and first row, then the Conflict error while conflicts remain, otherwise the end
//	FLOOD           a result's schema and first row, then 64 rows more once a CancelRequest arrives, and no end
//	DEAF            no answer, a CancelRequest included
//	CLEANUP         Transient/ROLLBACK_CLEANUP_FAILED
//	COMMIT, while terminations remain: SessionTerminated, or SessionEnded with endings set, and the connection's end
//	ROLLBACK, while rollback failures remain: Internal/INTERNAL_ERROR
//	ROLLBACK, while rollback drops remain: the connection's end
//	SUBSCRIBE …     an MqlOk naming sub_N, session state Subscriptions
//	UNSUBSCRIBE …   MqlOk
//	anything else   an affected count of 1
//
// A statement's command is its first word in any case, past comments and the white space MQL skips. A ResetSession is
// answered with ResetOk, with Internal/INTERNAL_ERROR while failReset is set, and not at all while deafReset is.
type engine struct {
	t         *testing.T
	ln        net.Listener
	connects  atomic.Int32
	resets    atomic.Int32
	pings     atomic.Int32
	conflicts atomic.Int32
	// terminations is how many COMMITs a SessionTerminated answers; rollbackFailures how many ROLLBACKs fail, and
	// rollbackDrops how many end the connection instead of an answer.
	terminations     atomic.Int32
	endings          atomic.Bool
	rollbackFailures atomic.Int32
	rollbackDrops    atomic.Int32
	failReset        atomic.Bool
	deafReset        atomic.Bool
	mute             atomic.Bool
	mu               sync.Mutex
	texts            []string
	refusal          func(id uint32, state protocol.SessionState) []byte
	conns            []*engineConn
}

type engineRequest struct {
	id     uint32
	op     protocol.Opcode
	mql    string
	cancel chan struct{}
}

type engineConn struct {
	e         *engine
	nc        net.Conn
	writeMu   sync.Mutex
	mu        sync.Mutex
	queue     chan *engineRequest
	pending   map[uint32]*engineRequest
	inTx      bool
	subs      int
	cancelled map[uint32]bool
	// log is every ExecuteMql text and every ResetSession, as resetMark, the connection read, in the order it read them.
	log []string
}

// resetMark stands for a ResetSession in a connection's log.
const resetMark = "(ResetSession)"

func newEngine(t *testing.T) *engine {
	t.Helper()
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	e := &engine{t: t, ln: ln}
	go func() {
		for {
			nc, err := ln.Accept()
			if err != nil {
				return
			}
			ec := &engineConn{e: e, nc: nc, queue: make(chan *engineRequest, 1024), pending: map[uint32]*engineRequest{}, cancelled: map[uint32]bool{}}
			e.mu.Lock()
			e.conns = append(e.conns, ec)
			e.mu.Unlock()
			go ec.read()
			go ec.run()
		}
	}()
	t.Cleanup(func() {
		_ = ln.Close()
		e.mu.Lock()
		defer e.mu.Unlock()
		for _, c := range e.conns {
			_ = c.nc.Close()
		}
	})
	return e
}

func (e *engine) config() *mnemic.Config {
	cfg, _ := mnemic.ParseConfig("tcp://app:secret@" + e.ln.Addr().String() + "/shop")
	return cfg
}

// refuse sets the error a REFUSED statement is answered with.
func (e *engine) refuse(class protocol.ErrorClass, code string) {
	e.mu.Lock()
	defer e.mu.Unlock()
	e.refusal = func(id uint32, state protocol.SessionState) []byte {
		return kit.Error(id, state, class, code, "Refused.")
	}
}

func (e *engine) poolConfig() *mnemic.PoolConfig {
	return &mnemic.PoolConfig{Config: *e.config()}
}

// statements are every ExecuteMql the engine read, on every connection, in the order it read them.
func (e *engine) statements() []string {
	e.mu.Lock()
	defer e.mu.Unlock()
	return append([]string(nil), e.texts...)
}

// afterResets is, for every ResetSession any connection read, what that connection read next: an ExecuteMql's text,
// resetMark for another ResetSession, or nothing when it read nothing more.
func (e *engine) afterResets() []string {
	e.mu.Lock()
	defer e.mu.Unlock()
	var next []string
	for _, c := range e.conns {
		for i, entry := range c.log {
			if entry != resetMark {
				continue
			}
			if i+1 < len(c.log) {
				next = append(next, c.log[i+1])
			}
		}
	}
	return next
}

// connection is the n-th connection the engine accepted.
func (e *engine) connection(n int) *engineConn {
	deadline := time.Now().Add(5 * time.Second)
	for time.Now().Before(deadline) {
		e.mu.Lock()
		if n < len(e.conns) {
			c := e.conns[n]
			e.mu.Unlock()
			return c
		}
		e.mu.Unlock()
		time.Sleep(5 * time.Millisecond)
	}
	e.t.Fatalf("the engine has no connection %d", n)
	return nil
}

func (c *engineConn) write(frames ...[]byte) {
	c.writeMu.Lock()
	defer c.writeMu.Unlock()
	for _, f := range frames {
		if _, err := c.nc.Write(f); err != nil {
			return
		}
	}
}

func (c *engineConn) read() {
	defer close(c.queue)
	var reader protocol.FrameReader
	buf := make([]byte, 64<<10)
	for {
		n, err := c.nc.Read(buf)
		if err != nil {
			return
		}
		reader.Feed(buf[:n])
		for {
			frame, ok, err := reader.Next()
			if err != nil || !ok {
				break
			}
			body := frame.Body
			switch frame.Opcode {
			case protocol.OpPing:
				c.e.pings.Add(1)
				if !c.e.mute.Load() {
					c.write(kit.Pong(append([]byte{}, body...)))
				}
				continue
			case protocol.OpCancelRequest:
				target := binary.LittleEndian.Uint32(body)
				c.mu.Lock()
				if r := c.pending[target]; r != nil {
					c.cancelled[target] = true
					close(r.cancel)
					delete(c.pending, target)
				}
				c.mu.Unlock()
				continue
			}
			r := &engineRequest{id: binary.LittleEndian.Uint32(body), op: frame.Opcode, cancel: make(chan struct{})}
			if frame.Opcode == protocol.OpExecuteMql {
				at := 5
				if body[4]&0x04 != 0 {
					at += 8
				}
				length := int(binary.LittleEndian.Uint32(body[at:]))
				r.mql = string(body[at+4 : at+4+length])
				c.e.mu.Lock()
				c.e.texts = append(c.e.texts, r.mql)
				c.log = append(c.log, r.mql)
				c.e.mu.Unlock()
			}
			if frame.Opcode == protocol.OpResetSession {
				c.e.mu.Lock()
				c.log = append(c.log, resetMark)
				c.e.mu.Unlock()
			}
			c.mu.Lock()
			c.pending[r.id] = r
			c.mu.Unlock()
			c.queue <- r
		}
	}
}

func (c *engineConn) state() protocol.SessionState {
	var s protocol.SessionState
	if c.inTx {
		s |= protocol.SessionTransaction
	}
	if c.subs > 0 {
		s |= protocol.SessionSubscriptions
	}
	return s
}

func (c *engineConn) run() {
	for r := range c.queue {
		c.mu.Lock()
		cancelled := c.cancelled[r.id]
		delete(c.pending, r.id)
		if cancelled {
			c.mu.Unlock()
			c.write(kit.Error(r.id, c.state(), protocol.ClassCancellation, "CANCELLED", "Statement cancelled."))
			continue
		}
		c.pending[r.id] = r
		c.mu.Unlock()
		c.answer(r)
		c.mu.Lock()
		delete(c.pending, r.id)
		c.mu.Unlock()
	}
}

func (c *engineConn) answer(r *engineRequest) {
	e := c.e
	switch r.op {
	case protocol.OpConnect:
		e.connects.Add(1)
		c.write(kit.ConnectOk(r.id, 1, "1.0.0+engine"))
		return
	case protocol.OpResetSession:
		e.resets.Add(1)
		if e.deafReset.Load() {
			return
		}
		if e.failReset.Load() {
			c.write(kit.Error(r.id, 0, protocol.ClassInternal, "INTERNAL_ERROR", "The reset failed."))
			return
		}
		c.inTx, c.subs = false, 0
		c.write(kit.ResetOk(r.id, 1))
		return
	}
	word := command(r.mql)
	switch {
	case word == "SET":
		c.write(kit.MqlOk(r.id, c.state()|protocol.SessionSettings, -1, ""))
	case word == "BEGIN":
		c.inTx = true
		c.write(beginOk(r.id))
	case word == "COMMIT" && e.terminations.Load() > 0:
		e.terminations.Add(-1)
		if e.endings.Load() {
			c.write(kit.SessionEnded("MAINTENANCE"))
		} else {
			c.write(kit.SessionTerminated())
		}
		_ = c.nc.Close()
	case word == "COMMIT":
		c.inTx = false
		if e.conflicts.Load() > 0 {
			e.conflicts.Add(-1)
			c.write(kit.Error(r.id, 0, protocol.ClassConflict, "TX_CONFLICT_FWW", "Another transaction wrote first."))
			return
		}
		c.write(kit.MqlOk(r.id, 0, -1, "Committed."))
	case word == "ROLLBACK" && e.rollbackDrops.Load() > 0:
		e.rollbackDrops.Add(-1)
		_ = c.nc.Close()
	case word == "ROLLBACK" && e.rollbackFailures.Load() > 0:
		e.rollbackFailures.Add(-1)
		c.write(kit.Error(r.id, c.state(), protocol.ClassInternal, "INTERNAL_ERROR", "The rollback failed."))
	case word == "ROLLBACK":
		c.inTx = false
		c.write(kit.MqlOk(r.id, 0, -1, "Rolled back."))
	case word == "CONFLICT" && e.conflicts.Load() > 0:
		e.conflicts.Add(-1)
		c.write(kit.Error(r.id, c.state(), protocol.ClassConflict, "TX_CONFLICT_FWW", "Another transaction wrote first."))
	case word == "FAIL":
		c.write(kit.Error(r.id, c.state(), protocol.ClassUser, "COLLECTION_NOT_FOUND", "No such collection."))
	case word == "HANG":
		<-r.cancel
		// The answer comes a moment after the cancel, as a statement stops at its next cancellation point.
		time.Sleep(100 * time.Millisecond)
		switch _, stop, _ := strings.Cut(r.mql, " "); stop {
		case "":
			c.write(kit.Error(r.id, c.state(), protocol.ClassCancellation, "CANCELLED", "Statement cancelled."))
		case "END":
			c.write(kit.SessionEnded("MAINTENANCE"))
			_ = c.nc.Close()
		case "TERMINATE":
			c.write(kit.SessionTerminated())
			_ = c.nc.Close()
		default:
			c.write(kit.Error(r.id, c.state(), protocol.ClassTransient, stop, "Statement stopped."))
		}
	case word == "FLOOD":
		c.write(kit.ResultSchema(r.id, kit.IDSchema), kit.IDRow(r.id, 1))
		<-r.cancel
		for i := range 64 {
			c.write(kit.IDRow(r.id, int32(i+2)))
		}
	case word == "DEAF":
		<-r.cancel
	case word == "CLEANUP":
		c.write(kit.Error(r.id, c.state(), protocol.ClassTransient, "ROLLBACK_CLEANUP_FAILED", "The rollback's cleanup failed."))
	case word == "STREAM":
		c.write(kit.ResultSchema(r.id, kit.IDSchema), kit.IDRow(r.id, 1))
		<-r.cancel
		c.write(kit.Error(r.id, c.state(), protocol.ClassCancellation, "CANCELLED", "Statement cancelled."))
	case word == "ROWSCONFLICT":
		c.write(kit.ResultSchema(r.id, kit.IDSchema), kit.IDRow(r.id, 1))
		if e.conflicts.Load() > 0 {
			e.conflicts.Add(-1)
			c.write(kit.Error(r.id, c.state(), protocol.ClassConflict, "TX_CONFLICT_FWW", "Another transaction wrote first."))
			return
		}
		c.write(kit.ResultEnd(r.id, c.state(), false))
	case word == "PREFIX":
		c.write(kit.ResultSchema(r.id, kit.IDSchema), kit.IDRow(r.id, 1))
		<-r.cancel
		c.write(kit.ResultEnd(r.id, c.state(), false))
	case word == "DROP":
		_ = c.nc.Close()
	case word == "ABORT":
		_ = c.nc.(*net.TCPConn).SetLinger(0)
		_ = c.nc.Close()
	case word == "FAULT":
		c.write(kit.Pong([]byte{1}))
	case word == "TERMINATE":
		c.write(kit.SessionTerminated())
		_ = c.nc.Close()
	case word == "REFUSED":
		e.mu.Lock()
		refusal := e.refusal
		e.mu.Unlock()
		c.write(refusal(r.id, c.state()))
	case word == "END":
		c.write(kit.SessionEnded("MAINTENANCE"))
		_ = c.nc.Close()
	case word == "OVERRUN":
		c.write(append(kit.SessionTerminated(), kit.Pong([]byte{1})...))
		_ = c.nc.Close()
	case word == "FROM":
		c.write(kit.ResultSchema(r.id, kit.IDSchema), kit.IDRow(r.id, 1), kit.IDRow(r.id, 2), kit.IDRow(r.id, 3), kit.ResultEnd(r.id, c.state(), false))
	case word == "SUBSCRIBE":
		c.subs++
		c.write(kit.SubscribeOk(r.id, "sub_"+string(rune('0'+c.subs)), protocol.SubscriptionChange))
	case word == "UNSUBSCRIBE":
		c.subs = max(c.subs-1, 0)
		c.write(kit.MqlOk(r.id, c.state(), -1, "Unsubscribed."))
	default:
		c.write(kit.MqlOk(r.id, c.state(), 1, "1 document(s) affected."))
	}
}

// command is the word a statement begins with, in upper case, past the white space and comments the lexer skips, or
// empty when it begins with no word.
func command(text string) string {
	s := mql.NewScanner(text)
	for {
		token, ok := s.Next()
		switch {
		case !ok:
			return ""
		case token.Kind == mql.LineComment || token.Kind == mql.BlockComment:
			continue
		case token.Kind == mql.Word:
			return strings.ToUpper(text[token.Start:token.End])
		}
		return ""
	}
}

// beginOk is the MqlOk of BEGIN TRANSACTION, naming a transaction.
func beginOk(id uint32) []byte {
	body := binary.LittleEndian.AppendUint32(nil, id)
	body = append(body, byte(protocol.SessionTransaction), byte(protocol.ResultDone))
	body = binary.LittleEndian.AppendUint64(body, 0)
	body = append(body, 0, 0, 1)
	body = append(body, 0x01, 0x93, 0xf2, 0xa1, 0x7b, 0x5c, 0x7d, 0x11, 0x8e, 0x2a, 0x91, 0xb7, 0xc4, 0xd0, 0x5f, 0x13)
	return protocol.AppendFrame(nil, protocol.OpMqlOk, append(body, 0))
}

// eventually waits for a condition, failing the test after a few seconds.
func eventually(t *testing.T, what string, condition func() bool) {
	t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for !condition() {
		if time.Now().After(deadline) {
			t.Fatalf("%s did not happen", what)
		}
		time.Sleep(5 * time.Millisecond)
	}
}
