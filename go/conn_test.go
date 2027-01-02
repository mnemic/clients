// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"bytes"
	"context"
	"encoding/binary"
	"errors"
	"net"
	"strings"
	"sync"
	"testing"
	"time"

	mnemic "mnemic.io/go"
	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

// peer is the server side of one connection a test scripts.
type peer struct {
	t      *testing.T
	nc     net.Conn
	reader protocol.FrameReader
	buf    []byte
}

// next reads the next client frame, failing the test when none arrives within a few seconds.
func (p *peer) next() protocol.Frame {
	p.t.Helper()
	for {
		frame, ok, err := p.reader.Next()
		if err != nil {
			p.t.Fatalf("the client wrote a malformed frame: %v", err)
		}
		if ok {
			return protocol.Frame{Opcode: frame.Opcode, Body: append([]byte{}, frame.Body...)}
		}
		_ = p.nc.SetReadDeadline(time.Now().Add(5 * time.Second))
		n, err := p.nc.Read(p.buf)
		if err != nil {
			p.t.Fatalf("reading the client's frames: %v", err)
		}
		p.reader.Feed(p.buf[:n])
	}
}

// expect reads the next frame and requires its opcode, returning its request identifier and body.
func (p *peer) expect(op protocol.Opcode) (uint32, []byte) {
	p.t.Helper()
	frame := p.next()
	if frame.Opcode != op {
		p.t.Fatalf("the client wrote a %s, want a %s", frame.Opcode, op)
	}
	var id uint32
	if len(frame.Body) >= 4 {
		id = binary.LittleEndian.Uint32(frame.Body)
	}
	return id, frame.Body
}

func (p *peer) send(frames ...[]byte) {
	p.t.Helper()
	for _, f := range frames {
		if _, err := p.nc.Write(f); err != nil {
			p.t.Fatalf("writing to the client: %v", err)
		}
	}
}

// fakeServer accepts connections on loopback for a test to script.
type fakeServer struct {
	t     *testing.T
	ln    net.Listener
	peers chan *peer
}

func newFakeServer(t *testing.T) *fakeServer {
	t.Helper()
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	s := &fakeServer{t: t, ln: ln, peers: make(chan *peer, 8)}
	go func() {
		for {
			nc, err := ln.Accept()
			if err != nil {
				return
			}
			s.peers <- &peer{t: t, nc: nc, buf: make([]byte, 64<<10)}
		}
	}()
	t.Cleanup(func() { _ = ln.Close() })
	return s
}

func (s *fakeServer) config() *mnemic.Config {
	cfg, _ := mnemic.ParseConfig("tcp://app:secret@" + s.ln.Addr().String() + "/shop")
	return cfg
}

func (s *fakeServer) accept() *peer {
	s.t.Helper()
	select {
	case p := <-s.peers:
		s.t.Cleanup(func() { _ = p.nc.Close() })
		return p
	case <-time.After(5 * time.Second):
		s.t.Fatal("the client did not connect")
		return nil
	}
}

// open connects a client and answers its Connect.
func (s *fakeServer) open(mutate func(*mnemic.Config)) (*mnemic.Conn, *peer) {
	s.t.Helper()
	cfg := s.config()
	if mutate != nil {
		mutate(cfg)
	}
	type result struct {
		conn *mnemic.Conn
		err  error
	}
	done := make(chan result, 1)
	go func() {
		conn, err := mnemic.ConnectConfig(context.Background(), cfg)
		done <- result{conn, err}
	}()
	p := s.accept()
	id, body := p.expect(protocol.OpConnect)
	if !strings.Contains(string(body), "shop") {
		s.t.Fatalf("the Connect names no database: %x", body)
	}
	p.send(kit.ConnectOk(id, 1, "1.0.0+test"))
	r := <-done
	if r.err != nil {
		s.t.Fatal(r.err)
	}
	s.t.Cleanup(func() { _ = r.conn.Close() })
	return r.conn, p
}

type answer struct {
	result mnemic.Result
	err    error
}

func execAsync(ctx context.Context, conn *mnemic.Conn, mql string) chan answer {
	done := make(chan answer, 1)
	go func() {
		result, err := conn.Exec(ctx, mql)
		done <- answer{result, err}
	}()
	return done
}

func await(t *testing.T, done chan answer) answer {
	t.Helper()
	select {
	case a := <-done:
		return a
	case <-time.After(10 * time.Second):
		t.Fatal("the statement did not settle")
		return answer{}
	}
}

func TestExecAndQuery(t *testing.T) {
	s := newFakeServer(t)
	conn, p := s.open(nil)
	if conn.ServerVersion() != "1.0.0+test" || conn.SchemaLevel() != 1 {
		t.Fatalf("the Connect-Ok: %q %d", conn.ServerVersion(), conn.SchemaLevel())
	}
	done := execAsync(context.Background(), conn, "INSERT INTO [A].[B] ([Id]: 1)")
	id, _ := p.expect(protocol.OpExecuteMql)
	p.send(kit.MqlOk(id, 0, 1, "1 document(s) affected."))
	if a := await(t, done); a.err != nil || a.result.RowsAffected != 1 || a.result.HasRows {
		t.Fatalf("the write: %+v %v", a.result, a.err)
	}
	go func() {
		id, _ := p.expect(protocol.OpExecuteMql)
		p.send(kit.ResultSchema(id, kit.IDSchema), kit.IDRow(id, 1), kit.IDRow(id, 2), kit.ResultEnd(id, 0, false))
	}()
	rows, err := conn.Query(t.Context(), "FROM [A].[B]")
	if err != nil {
		t.Fatal(err)
	}
	var got []int32
	for row, err := range rows.All() {
		if err != nil {
			t.Fatal(err)
		}
		v, _ := row.Get("Id")
		got = append(got, v.(int32))
	}
	if len(got) != 2 || got[0] != 1 || got[1] != 2 || rows.Columns()[0] != "Id" || !rows.Result().HasRows || rows.Result().Rows != 2 {
		t.Fatalf("the rows %v, the result %+v", got, rows.Result())
	}
	go func() {
		id, _ := p.expect(protocol.OpExecuteMql)
		p.send(kit.Error(id, 0, protocol.ClassUser, "COLLECTION_NOT_FOUND", "Collection '[A].[C]' does not exist."))
	}()
	_, err = conn.Query(t.Context(), "FROM [A].[C]")
	var e *mnemic.Error
	if !errors.As(err, &e) || e.Code != "COLLECTION_NOT_FOUND" || !errors.Is(err, mnemic.ClassUser) || errors.Is(err, mnemic.ClassConflict) {
		t.Fatalf("a statement error: %v", err)
	}
	if _, err := conn.Exec(t.Context(), "FROM [A].[B]", 7); err == nil {
		t.Fatal("a positional argument was accepted")
	}
}

// TestCancellationTable holds the committed-outcome rule: a statement whose context is done gets one CancelRequest,
// and its own answer decides what the call reports (requests.md#cancellation).
func TestCancellationTable(t *testing.T) {
	cases := []struct {
		name   string
		answer func(id uint32) [][]byte
		check  func(t *testing.T, a answer)
	}{
		{"an MqlOk is the statement's result", func(id uint32) [][]byte { return [][]byte{kit.MqlOk(id, 0, 1, "")} },
			func(t *testing.T, a answer) {
				if a.err != nil || a.result.RowsAffected != 1 {
					t.Fatalf("%+v %v", a.result, a.err)
				}
			}},
		{"rows of a completed statement are its result", func(id uint32) [][]byte {
			return [][]byte{kit.ResultSchema(id, kit.IDSchema), kit.IDRow(id, 1), kit.ResultEnd(id, 0, true)}
		}, func(t *testing.T, a answer) {
			if a.err != nil || !a.result.StatementOutcome || a.result.Rows != 1 {
				t.Fatalf("%+v %v", a.result, a.err)
			}
		}},
		{"rows of a query are a cancellation", func(id uint32) [][]byte {
			return [][]byte{kit.ResultSchema(id, kit.IDSchema), kit.IDRow(id, 1), kit.ResultEnd(id, 0, false)}
		}, func(t *testing.T, a answer) {
			var c *mnemic.CanceledError
			if !errors.As(a.err, &c) || !errors.Is(a.err, context.Canceled) || c.Outcome != mnemic.OutcomeNone {
				t.Fatalf("%v", a.err)
			}
		}},
		{"a Cancellation error is a cancellation", func(id uint32) [][]byte {
			return [][]byte{kit.Error(id, 0, protocol.ClassCancellation, "CANCELLED", "Statement cancelled.")}
		}, func(t *testing.T, a answer) {
			var c *mnemic.CanceledError
			if !errors.As(a.err, &c) || c.Server == nil || c.Server.Code != "CANCELLED" || !errors.Is(a.err, mnemic.ClassCancellation) {
				t.Fatalf("%v", a.err)
			}
		}},
		{"a drain of the statement is a cancellation", func(id uint32) [][]byte {
			return [][]byte{kit.Error(id, 0, protocol.ClassTransient, "STATEMENT_DRAINED", "The statement was drained.")}
		}, func(t *testing.T, a answer) {
			var c *mnemic.CanceledError
			if !errors.As(a.err, &c) || c.Server == nil || c.Server.Code != "STATEMENT_DRAINED" || !errors.Is(a.err, context.Canceled) {
				t.Fatalf("%v", a.err)
			}
		}},
		{"a catalog publication that stopped the statement is a cancellation", func(id uint32) [][]byte {
			return [][]byte{kit.Error(id, 0, protocol.ClassTransient, "CATALOG_PUBLICATION_RETRY", "The catalog changed.")}
		}, func(t *testing.T, a answer) {
			if !errors.Is(a.err, context.Canceled) {
				t.Fatalf("%v", a.err)
			}
		}},
		{"the end of the session is a cancellation", func(uint32) [][]byte {
			return [][]byte{kit.SessionTerminated()}
		}, func(t *testing.T, a answer) {
			var c *mnemic.CanceledError
			if !errors.As(a.err, &c) || c.Server == nil || c.Server.Code != "SESSION_TERMINATED" || !errors.Is(a.err, context.Canceled) {
				t.Fatalf("%v", a.err)
			}
		}},
		{"the end of the session a plugin asked for is a cancellation", func(uint32) [][]byte {
			return [][]byte{kit.SessionEnded("MAINTENANCE")}
		}, func(t *testing.T, a answer) {
			var c *mnemic.CanceledError
			if !errors.As(a.err, &c) || c.Server == nil || c.Server.Code != "SESSION_ENDED" || !errors.Is(a.err, context.Canceled) {
				t.Fatalf("%v", a.err)
			}
		}},
		{"another error is that error", func(id uint32) [][]byte {
			return [][]byte{kit.Error(id, 0, protocol.ClassConflict, "TX_CONFLICT_FWW", "conflict")}
		}, func(t *testing.T, a answer) {
			var e *mnemic.Error
			if !errors.As(a.err, &e) || e.Code != "TX_CONFLICT_FWW" || errors.Is(a.err, context.Canceled) {
				t.Fatalf("%v", a.err)
			}
		}},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			s := newFakeServer(t)
			conn, p := s.open(nil)
			ctx, cancel := context.WithCancel(context.Background())
			done := execAsync(ctx, conn, "UPDATE [A].[B] SET ([N]: 1) RETURNING [Id]")
			id, _ := p.expect(protocol.OpExecuteMql)
			cancel()
			if target, _ := p.expect(protocol.OpCancelRequest); target != id {
				t.Fatalf("the CancelRequest names %d, want %d", target, id)
			}
			p.send(c.answer(id)...)
			c.check(t, await(t, done))
		})
	}
}

func TestCancelledQueryHoldsItsRowsUntilTheAnswerSaysWhatTheyAre(t *testing.T) {
	for _, outcome := range []bool{false, true} {
		s := newFakeServer(t)
		conn, p := s.open(nil)
		ctx, cancel := context.WithCancel(context.Background())
		go func() {
			id, _ := p.expect(protocol.OpExecuteMql)
			p.send(kit.ResultSchema(id, kit.IDSchema), kit.IDRow(id, 1))
			p.expect(protocol.OpCancelRequest)
			p.send(kit.IDRow(id, 2), kit.ResultEnd(id, 0, outcome))
		}()
		rows, err := conn.Query(ctx, "FROM [A].[B]")
		if err != nil {
			t.Fatal(err)
		}
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		cancel()
		read := 1
		for rows.Next() {
			read++
		}
		if outcome && (rows.Err() != nil || read != 2) {
			t.Fatalf("a completed statement's rows: %d %v", read, rows.Err())
		}
		if !outcome && (!errors.Is(rows.Err(), context.Canceled) || read != 1) {
			t.Fatalf("a cancelled query's rows: %d %v", read, rows.Err())
		}
	}
}

func TestCancelGraceClosesTheConnection(t *testing.T) {
	s := newFakeServer(t)
	conn, p := s.open(func(c *mnemic.Config) { c.CancelGrace = 200 * time.Millisecond })
	ctx, cancel := context.WithCancel(context.Background())
	done := execAsync(ctx, conn, "INSERT INTO [A].[B] ([Id]: 1)")
	p.expect(protocol.OpExecuteMql)
	cancel()
	p.expect(protocol.OpCancelRequest)
	a := await(t, done)
	var ce *mnemic.ConnectionError
	if !errors.As(a.err, &ce) || ce.Outcome != mnemic.OutcomeUnknown || !errors.Is(a.err, context.Canceled) {
		t.Fatalf("an unanswered cancel: %v", a.err)
	}
	select {
	case <-conn.Done():
	case <-time.After(5 * time.Second):
		t.Fatal("the connection stayed open")
	}
}

func TestStatementWithdrawnBeforeItIsWritten(t *testing.T) {
	s := newFakeServer(t)
	conn, p := s.open(nil)
	var pending []chan answer
	for range protocol.MaxPendingRequests {
		pending = append(pending, execAsync(context.Background(), conn, "FROM [A].[B]"))
	}
	var ids []uint32
	for range protocol.MaxPendingRequests {
		id, _ := p.expect(protocol.OpExecuteMql)
		ids = append(ids, id)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 100*time.Millisecond)
	defer cancel()
	a := await(t, execAsync(ctx, conn, "INSERT INTO [A].[B] ([Id]: 1)"))
	var c *mnemic.CanceledError
	if !errors.As(a.err, &c) || c.Outcome != mnemic.OutcomeNotSent || !errors.Is(a.err, context.DeadlineExceeded) {
		t.Fatalf("a statement withdrawn from the window: %v", a.err)
	}
	for _, id := range ids {
		p.send(kit.MqlOk(id, 0, -1, ""))
	}
	for _, done := range pending {
		if a := await(t, done); a.err != nil {
			t.Fatal(a.err)
		}
	}
	// The withdrawn statement never reached the server: the next frame is the next statement.
	done := execAsync(context.Background(), conn, "FROM [A].[B]")
	id, body := p.expect(protocol.OpExecuteMql)
	if strings.Contains(string(body), "INSERT") {
		t.Fatal("the withdrawn statement was written")
	}
	p.send(kit.MqlOk(id, 0, -1, ""))
	await(t, done)
}

func TestFaultsAndTheEndOfTheStream(t *testing.T) {
	s := newFakeServer(t)
	conn, p := s.open(nil)
	done := execAsync(context.Background(), conn, "FROM [A].[B]")
	p.expect(protocol.OpExecuteMql)
	p.send(kit.Pong([]byte{1}))
	var perr *mnemic.ProtocolError
	if a := await(t, done); !errors.As(a.err, &perr) || perr.Outcome != mnemic.OutcomeUnknown || perr.Category != protocol.FaultCorrelation {
		t.Fatalf("a request on a faulted connection: %v", a.err)
	}
	<-conn.Done()
	if !errors.As(conn.Err(), &perr) {
		t.Fatalf("the connection's error: %v", conn.Err())
	}
	if _, err := conn.Exec(t.Context(), "FROM [A].[B]"); err == nil {
		t.Fatal("a faulted connection took a statement")
	}

	conn, p = s.open(nil)
	done = execAsync(context.Background(), conn, "INSERT INTO [A].[B] ([Id]: 1)")
	p.expect(protocol.OpExecuteMql)
	_ = p.nc.Close()
	var ce *mnemic.ConnectionError
	if a := await(t, done); !errors.As(a.err, &ce) || ce.Outcome != mnemic.OutcomeUnknown {
		t.Fatalf("a write when the server's stream ended: %v", a.err)
	}

	conn, p = s.open(nil)
	done = execAsync(context.Background(), conn, "FROM [A].[B]")
	p.expect(protocol.OpExecuteMql)
	p.send(kit.SessionTerminated())
	var e *mnemic.Error
	if a := await(t, done); !errors.As(a.err, &e) || e.Code != "SESSION_TERMINATED" {
		t.Fatalf("a request of a terminated session: %v", a.err)
	}
	<-conn.Done()
}

func TestHeartbeatAndPing(t *testing.T) {
	s := newFakeServer(t)
	conn, p := s.open(func(c *mnemic.Config) { c.HeartbeatInterval = 100 * time.Millisecond })
	started := time.Now()
	_, body := p.expect(protocol.OpPing)
	if time.Since(started) > 3*time.Second || len(body) != 8 {
		t.Fatalf("the heartbeat's Ping: %x after %s", body, time.Since(started))
	}
	p.send(kit.Pong(body))
	pinged := make(chan error, 1)
	go func() { pinged <- conn.Ping(context.Background()) }()
	for {
		_, body = p.expect(protocol.OpPing)
		p.send(kit.Pong(body))
		select {
		case err := <-pinged:
			if err != nil {
				t.Fatal(err)
			}
			return
		case <-time.After(50 * time.Millisecond):
		}
	}
}

func TestLeavingRowsEarlyCancelsTheRest(t *testing.T) {
	s := newFakeServer(t)
	conn, p := s.open(nil)
	var wg sync.WaitGroup
	wg.Add(1)
	go func() {
		defer wg.Done()
		id, _ := p.expect(protocol.OpExecuteMql)
		p.send(kit.ResultSchema(id, kit.IDSchema), kit.IDRow(id, 1), kit.IDRow(id, 2))
		p.expect(protocol.OpCancelRequest)
		p.send(kit.IDRow(id, 3), kit.ResultEnd(id, 0, false))
		next, _ := p.expect(protocol.OpExecuteMql)
		p.send(kit.MqlOk(next, 0, -1, ""))
	}()
	rows, err := conn.Query(t.Context(), "FROM [A].[B]")
	if err != nil {
		t.Fatal(err)
	}
	for row := range rows.All() {
		if v, _ := row.Get("Id"); v != int32(1) {
			t.Fatalf("the first row %v", row)
		}
		break
	}
	if _, err := conn.Exec(t.Context(), "COMMIT"); err != nil {
		t.Fatal(err)
	}
	wg.Wait()
}

// TestTheConnectAsksForTheAnswersTheClientReads asks for every feature the client reads, and connects without them to a
// server of the 1.0 releases, which refuses the field and leaves the connection open.
func TestTheConnectAsksForTheAnswersTheClientReads(t *testing.T) {
	s := newFakeServer(t)
	type opened struct {
		conn *mnemic.Conn
		err  error
	}
	done := make(chan opened, 1)
	go func() {
		conn, err := mnemic.ConnectConfig(context.Background(), s.config())
		done <- opened{conn, err}
	}()
	p := s.accept()
	first, body := p.expect(protocol.OpConnect)
	if asked := protocol.Features(binary.LittleEndian.Uint32(body[len(body)-4:])); asked != protocol.FeaturesRead {
		t.Fatalf("the Connect asks for %s", asked)
	}
	p.send(kit.Error(first, 0, protocol.ClassUser, "MALFORMED_REQUEST", "Connect has trailing bytes."))
	second, without := p.expect(protocol.OpConnect)
	if second == first || len(without) != len(body)-4 {
		t.Fatalf("the Connect went again as request %d, %x", second, without)
	}
	p.send(kit.ConnectOk(second, 1, "1.0.1"))
	c := <-done
	if c.err != nil {
		t.Fatal(c.err)
	}
	t.Cleanup(func() { _ = c.conn.Close() })
	answered := execAsync(context.Background(), c.conn, "FROM [A].[B]")
	id, _ := p.expect(protocol.OpExecuteMql)
	p.send(kit.MqlOk(id, 0, 1, ""))
	if a := await(t, answered); a.err != nil {
		t.Fatal(a.err)
	}
}

// TestSessionParametersAreGivenAtConnect gives the Config's session parameters at connect, those of its URL among them,
// and to every connection of a pool, whose parameters a later change of the Config leaves as they were.
func TestSessionParametersAreGivenAtConnect(t *testing.T) {
	s := newFakeServer(t)
	cfg, err := mnemic.ParsePoolConfig("tcp://app:secret@" + s.ln.Addr().String() + "/shop?set.slow_query_threshold=250ms")
	if err != nil {
		t.Fatal(err)
	}
	cfg.SessionParameters = append(cfg.SessionParameters, mnemic.SessionParameter{Name: "kit.optional", Value: "x", Optional: true})
	want, err := protocol.AppendConnectRequest(nil, 1, protocol.ConnectRequest{Database: "shop", User: "app", Password: "secret", Features: protocol.FeaturesRead,
		Parameters: []protocol.SessionParameter{{Name: "kit.optional", Value: "x", Optional: true}, {Name: "slow_query_threshold", Value: "250ms"}}})
	if err != nil {
		t.Fatal(err)
	}
	pool, err := mnemic.NewPoolConfig(cfg)
	if err != nil {
		t.Fatal(err)
	}
	cfg.SessionParameters[0].Value = "changed"
	for range 2 {
		acquired := make(chan error, 1)
		go func() {
			lease, err := pool.Acquire(context.Background())
			if err == nil {
				defer lease.Release()
			}
			acquired <- err
			<-t.Context().Done()
		}()
		p := s.accept()
		id, body := p.expect(protocol.OpConnectWithSessionParameters)
		if !bytes.Equal(body, want[5:]) {
			t.Fatalf("the Connect is\n%x, want\n%x", body, want[5:])
		}
		p.send(kit.ConnectOk(id, 1, "1.1.0"))
		if err := <-acquired; err != nil {
			t.Fatal(err)
		}
	}
}

// TestARequiredSessionParameterFailsOnAnOlderServer fails the connect with the server's code, and says why.
func TestARequiredSessionParameterFailsOnAnOlderServer(t *testing.T) {
	s := newFakeServer(t)
	cfg := s.config()
	cfg.SessionParameters = []mnemic.SessionParameter{{Name: "kit.p", Value: "x"}}
	done := make(chan error, 1)
	go func() {
		_, err := mnemic.ConnectConfig(context.Background(), cfg)
		done <- err
	}()
	p := s.accept()
	id, _ := p.expect(protocol.OpConnectWithSessionParameters)
	p.send(kit.Error(id, 0, protocol.ClassUser, "UNKNOWN_OPCODE", "Unknown opcode: 0x63"))
	err := <-done
	var refused *mnemic.Error
	if !errors.As(err, &refused) || refused.Code != "UNKNOWN_OPCODE" || !strings.Contains(refused.Message, "session parameters at connect") {
		t.Fatalf("the connect failed with %v", err)
	}
}

func TestConnectRefusedAndUnanswered(t *testing.T) {
	s := newFakeServer(t)
	done := make(chan error, 1)
	go func() {
		_, err := mnemic.ConnectConfig(context.Background(), s.config())
		done <- err
	}()
	p := s.accept()
	id, _ := p.expect(protocol.OpConnect)
	p.send(kit.Error(id, 0, protocol.ClassUser, "AUTHENTICATION_FAILED", "Authentication failed."))
	var e *mnemic.Error
	if err := <-done; !errors.As(err, &e) || e.Code != "AUTHENTICATION_FAILED" {
		t.Fatalf("a refused Connect: %v", err)
	}
	// The context alone bounds the Connect's answer, as the conventions' defaults bound only the TCP open and TLS.
	started := time.Now()
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 300*time.Millisecond)
		defer cancel()
		_, err := mnemic.ConnectConfig(ctx, s.config())
		done <- err
	}()
	s.accept()
	if err := <-done; err == nil || time.Since(started) > 5*time.Second {
		t.Fatalf("an unanswered Connect: %v after %s", err, time.Since(started))
	}
}

// TestEveryAddressIsTried connects through a host name that resolves to an address nothing listens on before the
// one the server listens on, where the resolver gives both.
func TestEveryAddressIsTried(t *testing.T) {
	addrs, err := net.DefaultResolver.LookupIPAddr(t.Context(), "localhost")
	if err != nil || len(addrs) < 2 {
		t.Fatalf("localhost resolves to %v (%v); the test needs two addresses", addrs, err)
	}
	ln, err := net.Listen("tcp", net.JoinHostPort(addrs[len(addrs)-1].String(), "0"))
	if err != nil {
		t.Fatal(err)
	}
	s := &fakeServer{t: t, ln: ln, peers: make(chan *peer, 1)}
	go func() {
		nc, err := ln.Accept()
		if err == nil {
			s.peers <- &peer{t: t, nc: nc, buf: make([]byte, 4096)}
		}
	}()
	t.Cleanup(func() { _ = ln.Close() })
	_, port, _ := net.SplitHostPort(ln.Addr().String())
	_, _ = s.open(func(c *mnemic.Config) { c.Host = "localhost"; c.Port = atoi(port) })
}

func atoi(s string) int {
	n := 0
	for _, c := range s {
		n = n*10 + int(c-'0')
	}
	return n
}
