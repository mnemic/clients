// SPDX-License-Identifier: Apache-2.0

package protocol_test

import (
	"bytes"
	"errors"
	"math"
	"strings"
	"testing"

	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

// ready is a core whose Connect succeeded on a bound database at schema level 3.
func ready(t *testing.T, opts protocol.Options) *protocol.Conn {
	t.Helper()
	c := protocol.NewConn(opts)
	id, err := c.Connect("shop", "app", "secret")
	if err != nil {
		t.Fatal(err)
	}
	c.Receive(kit.ConnectOk(id, 3, "1.0.0"))
	c.TakeOutgoing()
	if events := c.TakeEvents(); len(events) != 1 || c.Phase() != protocol.PhaseReady {
		t.Fatalf("the Connect: %v, phase %s", events, c.Phase())
	}
	return c
}

func execute(t *testing.T, c *protocol.Conn, mql string) uint32 {
	t.Helper()
	id, err := c.Execute(protocol.ExecuteMql{MQL: mql})
	if err != nil {
		t.Fatal(err)
	}
	return id
}

func faultOf(t *testing.T, c *protocol.Conn) protocol.FaultCategory {
	t.Helper()
	for _, e := range c.TakeEvents() {
		if f, ok := e.(protocol.Faulted); ok {
			if c.Phase() != protocol.PhaseFaulted || c.Reusable() {
				t.Fatalf("a faulted connection is %s and reusable %v", c.Phase(), c.Reusable())
			}
			return f.Err.Category
		}
	}
	t.Fatal("the connection did not fault")
	return 0
}

func frameCount(b []byte) int {
	var r protocol.FrameReader
	r.Feed(b)
	n := 0
	for {
		_, ok, err := r.Next()
		if err != nil || !ok {
			return n
		}
		n++
	}
}

// TestWindowHoldsAtMost64Requests holds the pending-request budget: the 65th statement waits unwritten until an
// answer frees room, and is written then.
func TestWindowHoldsAtMost64Requests(t *testing.T) {
	c := ready(t, protocol.Options{})
	var ids []uint32
	for range 65 {
		ids = append(ids, execute(t, c, "FROM [A].[B]"))
	}
	if got := frameCount(c.TakeOutgoing()); got != 64 || c.InFlight() != 64 || c.Queued() != 1 {
		t.Fatalf("%d frames written, %d in flight, %d queued", got, c.InFlight(), c.Queued())
	}
	c.Receive(kit.MqlOk(ids[0], 0, 0, ""))
	if got := frameCount(c.TakeOutgoing()); got != 1 || c.Queued() != 0 {
		t.Fatalf("an answer freed room for %d frames, %d still queued", got, c.Queued())
	}
}

func TestWindowBoundsTheBodyBytes(t *testing.T) {
	c := ready(t, protocol.Options{MaxPendingBytes: 100})
	execute(t, c, strings.Repeat("x", 60))
	second := execute(t, c, strings.Repeat("y", 60))
	if c.InFlight() != 1 || c.Queued() != 1 {
		t.Fatalf("%d in flight, %d queued", c.InFlight(), c.Queued())
	}
	if sent, err := c.Cancel(second); sent || err != nil {
		t.Fatalf("cancelling an unwritten statement: %v %v", sent, err)
	}
	events := c.TakeEvents()
	failed, ok := events[0].(protocol.RequestFailed)
	if len(events) != 1 || !ok || failed.Written || !errors.Is(failed.Err, protocol.ErrWithdrawn) {
		t.Fatalf("an unwritten statement withdrawn: %v", events)
	}
}

// TestBeforeConnect holds that a connection whose Connect has not succeeded runs no statement, keeps one request in
// flight, and keeps its frames within 16,384 bytes.
func TestBeforeConnect(t *testing.T) {
	c := protocol.NewConn(protocol.Options{})
	if _, err := c.Execute(protocol.ExecuteMql{MQL: "FROM [A].[B]"}); err == nil {
		t.Fatal("a statement before the Connect was accepted")
	}
	if _, err := c.Connect("shop", "app", strings.Repeat("p", 16_384)); err == nil {
		t.Fatal("a Connect over 16,384 bytes was accepted")
	}
	first, _ := c.Connect("shop", "app", "wrong")
	c.Connect("shop", "app", "secret")
	if c.InFlight() != 1 || c.Queued() != 1 {
		t.Fatalf("%d in flight and %d queued before a Connect succeeded", c.InFlight(), c.Queued())
	}
	if _, err := c.Cancel(first); err == nil {
		t.Fatal("a Connect was cancelled")
	}
	c.TakeOutgoing()
	c.Receive(kit.Error(first, 0, protocol.ClassUser, "AUTHENTICATION_FAILED", "Authentication failed."))
	if c.InFlight() != 1 || c.Queued() != 0 || frameCount(c.TakeOutgoing()) != 1 {
		t.Fatal("the second Connect was not written once the first was answered")
	}
}

func TestCancelWritesOneCancelRequest(t *testing.T) {
	c := ready(t, protocol.Options{})
	id := execute(t, c, "FROM [A].[B]")
	c.TakeOutgoing()
	for range 2 {
		c.Cancel(id)
	}
	if got := c.TakeOutgoing(); !bytes.Equal(got, protocol.AppendCancelRequest(nil, id)) {
		t.Fatalf("cancelling twice wrote %x", got)
	}
	c.Receive(kit.MqlOk(id, 0, 1, "1 document(s) affected."))
	events := c.TakeEvents()
	if ok, isOk := events[0].(protocol.MqlOk); !isOk || ok.AffectedCount != 1 {
		t.Fatalf("a cancelled write that completed: %v", events)
	}
	if sent, err := c.Cancel(id); sent || err != nil {
		t.Fatal("a settled statement was cancelled")
	}
}

func TestRequestIdentifiersRunOut(t *testing.T) {
	c := ready(t, protocol.Options{FirstRequestID: math.MaxUint32})
	if c.Reusable() {
		t.Fatal("a connection with no identifier left is reusable")
	}
	_, err := c.Execute(protocol.ExecuteMql{MQL: "FROM [A].[B]"})
	if refused := new(protocol.RefusedError); !errors.As(err, &refused) || errors.As(err, new(*protocol.ConnectionError)) || c.Phase() != protocol.PhaseReady {
		t.Fatalf("a statement without an identifier: %v, phase %s", err, c.Phase())
	}
}

// TestARefusalIsNoEnd refuses a request the connection cannot write for what it is, a frame over the limit in force,
// a statement before any Connect succeeded, with a *RefusedError, never the *ConnectionError of a connection that
// ended, also once it ended, and leaves the connection as it was: it takes the next request under the identifier the
// refused one did not use (conventions.md#retrying-transactions).
func TestARefusalIsNoEnd(t *testing.T) {
	isRefusal := func(err error) bool {
		var refused *protocol.RefusedError
		return errors.As(err, &refused) && !errors.As(err, new(*protocol.ConnectionError))
	}
	fresh := protocol.NewConn(protocol.Options{})
	if _, err := fresh.Execute(protocol.ExecuteMql{MQL: "FROM [A].[B]"}); !isRefusal(err) {
		t.Fatalf("a statement before the Connect: %v", err)
	}
	if _, err := fresh.Connect("shop", "app", strings.Repeat("p", 16_384)); !isRefusal(err) {
		t.Fatalf("a Connect over 16,384 bytes: %v", err)
	}
	c := ready(t, protocol.Options{})
	long := protocol.ExecuteMql{MQL: strings.Repeat("x", protocol.MaxFrameLength)}
	if _, err := c.Execute(long); !isRefusal(err) {
		t.Fatalf("a statement over the frame limit: %v", err)
	}
	// CheckExecute refuses it as Execute does, before a batch sends anything.
	if err := protocol.CheckExecute(long); !isRefusal(err) || protocol.CheckExecute(protocol.ExecuteMql{MQL: "FROM [A].[B]"}) != nil {
		t.Fatalf("a statement over the frame limit checked alone: %v", err)
	}
	if err := c.Ping(make([]byte, protocol.MaxFrameLength)); !isRefusal(err) {
		t.Fatalf("a Ping over the frame limit: %v", err)
	}
	if c.Phase() != protocol.PhaseReady || !c.Reusable() || len(c.TakeEvents()) != 0 || len(c.TakeOutgoing()) != 0 {
		t.Fatalf("a connection after its refusals: phase %s, reusable %t", c.Phase(), c.Reusable())
	}
	if id := execute(t, c, "FROM [A].[B]"); id != 2 {
		t.Fatalf("the statement after the refusals has the identifier %d", id)
	}
	// What a statement holds is checked before the connection is, so a statement refused for itself is refused so on
	// a connection that ended too, and only a sound one fails with the end.
	lost, terminated := ready(t, protocol.Options{}), ready(t, protocol.Options{})
	lost.ConnectionLost(errors.New("the peer went away"))
	terminated.Receive(kit.SessionTerminated())
	unbindable := protocol.ExecuteMql{MQL: "FROM [A].[B] WHERE [V] = @v", Params: []protocol.Parameter{{Name: "v", Value: []float32{float32(math.NaN())}}}}
	for _, ended := range []*protocol.Conn{lost, terminated} {
		if _, err := ended.Execute(long); !isRefusal(err) {
			t.Errorf("a statement over the frame limit after the end (%s): %v", ended.Phase(), err)
		}
		if _, err := ended.Execute(unbindable); !errors.As(err, new(*protocol.BindingError)) {
			t.Errorf("a value no tag carries after the end (%s): %v", ended.Phase(), err)
		}
		if _, err := ended.Execute(protocol.ExecuteMql{MQL: "FROM [A].[B]"}); err == nil || isRefusal(err) || errors.As(err, new(*protocol.BindingError)) {
			t.Errorf("a sound statement after the end (%s): %v", ended.Phase(), err)
		}
	}
}

func TestSessionStateMarksTheSessionUntilReset(t *testing.T) {
	c := ready(t, protocol.Options{})
	begin := execute(t, c, "BEGIN TRANSACTION")
	c.Receive(kit.MqlOk(begin, protocol.SessionTransaction, -1, "Transaction started."))
	commit := execute(t, c, "COMMIT")
	c.Receive(kit.MqlOk(commit, 0, -1, "Committed."))
	if c.SessionState() != 0 || !c.HoldsSessionState() {
		t.Fatal("an answer that reported state marks the session until a reset")
	}
	reset, _ := c.Reset()
	c.Receive(kit.ResetOk(reset, 3))
	if c.HoldsSessionState() || !c.Reusable() {
		t.Fatal("a reset clears the mark")
	}
	failed, _ := c.Reset()
	behind := execute(t, c, "FROM [A].[B]")
	c.TakeEvents()
	c.Receive(kit.Error(failed, 0, protocol.ClassInternal, "INTERNAL_ERROR", "no"))
	// A reset that fails closes the connection at once: the session can no longer be trusted (connection.md#reset-ok).
	events := c.TakeEvents()
	if _, ok := events[0].(protocol.ErrorReceived); !ok || c.Phase() != protocol.PhaseClosed || c.Reusable() {
		t.Fatalf("a failed reset: %v, phase %s", events, c.Phase())
	}
	var failedBehind bool
	for _, e := range events {
		if f, ok := e.(protocol.RequestFailed); ok && f.RequestID == behind && f.Written {
			failedBehind = true
		}
	}
	if !failedBehind || len(c.TakeOutgoing()) != 0 {
		t.Fatalf("the statement behind a failed reset: %v", events)
	}
	if _, err := c.Execute(protocol.ExecuteMql{MQL: "FROM [A].[B]"}); err == nil {
		t.Fatal("a connection whose reset failed took a statement")
	}
}

func TestBudgetRefusalMayOvertake(t *testing.T) {
	c := ready(t, protocol.Options{})
	first, second := execute(t, c, "FROM [A].[B]"), execute(t, c, "FROM [A].[B]")
	c.Receive(kit.Error(second, 0, protocol.ClassResourcePressure, "REQUEST_QUEUE_FULL", "full"))
	c.Receive(kit.MqlOk(first, 0, -1, ""))
	if c.Phase() != protocol.PhaseReady || len(c.TakeEvents()) != 2 {
		t.Fatal("a budget refusal ahead of an earlier answer faulted the connection")
	}
	third, fourth := execute(t, c, "FROM [A].[B]"), execute(t, c, "FROM [A].[B]")
	_ = third
	c.Receive(kit.Error(fourth, 0, protocol.ClassUser, "COLLECTION_NOT_FOUND", "no"))
	if faultOf(t, c) != protocol.FaultOrder {
		t.Fatal("an answer out of turn is an order fault")
	}
}

func TestSubscriptionRoutes(t *testing.T) {
	c := ready(t, protocol.Options{})
	sub := execute(t, c, "SUBSCRIBE TO [Shop].[Orders]")
	c.Receive(append(kit.SubscribeOk(sub, "sub_1", protocol.SubscriptionChange), kit.Change("sub_1", 7)...))
	events := c.TakeEvents()
	if len(events) != 2 {
		t.Fatalf("the first push right behind the MqlOk: %v", events)
	}
	if n, ok := events[1].(protocol.ChangeNotification); !ok || n.Key.Value != int32(7) {
		t.Fatalf("the push: %v", events[1])
	}
	c.Receive(kit.Change("sub_other", 1))
	if len(c.TakeEvents()) != 0 || c.Phase() != protocol.PhaseReady {
		t.Fatal("a push to a subscription not routed reaches nothing")
	}
	reset, _ := c.Reset()
	c.Receive(kit.ResetOk(reset, 3))
	events = c.TakeEvents()
	if dropped, ok := events[0].(protocol.RouteDropped); !ok || dropped.SubscriptionID != "sub_1" || len(c.Subscriptions()) != 0 {
		t.Fatalf("a reset drops the routes: %v", events)
	}
	again := execute(t, c, "SUBSCRIBE TO [Shop].[Orders]")
	c.Receive(kit.SubscribeOk(again, "sub_2", protocol.SubscriptionChange))
	twice := execute(t, c, "SUBSCRIBE TO [Shop].[Orders]")
	c.Receive(kit.SubscribeOk(twice, "sub_2", protocol.SubscriptionChange))
	if faultOf(t, c) != protocol.FaultBody {
		t.Fatal("a SUBSCRIBE naming a subscription the session holds is malformed")
	}
}

func TestPongs(t *testing.T) {
	c := ready(t, protocol.Options{})
	long := bytes.Repeat([]byte{7}, 100)
	c.Ping(long)
	c.Ping([]byte{1})
	c.Receive(kit.Pong(long[:64]))
	c.Receive(kit.Pong([]byte{1}))
	if events := c.TakeEvents(); len(events) != 2 || c.PingsOutstanding() != 0 {
		t.Fatalf("the Pongs: %v", events)
	}
	c.Receive(kit.Pong(nil))
	if faultOf(t, c) != protocol.FaultCorrelation {
		t.Fatal("a Pong without a Ping is a correlation fault")
	}
}

func TestSchemaLevelsOnlyRise(t *testing.T) {
	c := ready(t, protocol.Options{})
	c.Receive(kit.SchemaChanged(5))
	reset, _ := c.Reset()
	c.Receive(kit.ResetOk(reset, 4))
	if c.SchemaLevel() != 5 {
		t.Fatalf("the level after a lower Reset-Ok is %d", c.SchemaLevel())
	}
	c.Receive(kit.SchemaChanged(5))
	if faultOf(t, c) != protocol.FaultBody {
		t.Fatal("a SchemaChanged not above every level before it is malformed")
	}
}

func TestTheEndOfTheStream(t *testing.T) {
	c := ready(t, protocol.Options{MaxPendingRequests: 1})
	written, queued := execute(t, c, "FROM [A].[B]"), execute(t, c, "FROM [A].[B]")
	c.ConnectionLost(errors.New("reset by peer"))
	outcomes := map[uint32]protocol.RequestOutcome{}
	for _, e := range c.TakeEvents() {
		if f, ok := e.(protocol.RequestFailed); ok {
			var ce *protocol.ConnectionError
			if !errors.As(f.Err, &ce) {
				t.Fatalf("a request failed with %v", f.Err)
			}
			outcomes[f.RequestID] = ce.Outcome
		}
	}
	if outcomes[written] != protocol.OutcomeUnknown || outcomes[queued] != protocol.OutcomeNotSent {
		t.Fatalf("the outcomes: %v", outcomes)
	}
	if _, err := c.Execute(protocol.ExecuteMql{MQL: "FROM [A].[B]"}); err == nil {
		t.Fatal("an ended connection took a statement")
	}
}

// TestEveryLaterRequestFailsWithTheNotice fails every request sent after a SessionTerminated notice with the notice's
// class, code and message, whatever follows it: the stream's end the server sends behind it, a failure of the
// transport, the client's own close and a frame the notice puts out of place (connection.md#session-termination).
func TestEveryLaterRequestFailsWithTheNotice(t *testing.T) {
	for _, c := range []struct {
		name  string
		after func(c *protocol.Conn)
	}{
		{"nothing", func(*protocol.Conn) {}},
		{"the stream's end", func(c *protocol.Conn) { c.ReceiveEnd() }},
		{"the stream's end and the client's close", func(c *protocol.Conn) {
			c.ReceiveEnd()
			c.Close(nil)
		}},
		{"a failure of the transport", func(c *protocol.Conn) { c.ConnectionLost(errors.New("reset by peer")) }},
		{"the client's close", func(c *protocol.Conn) { c.Close(nil) }},
		{"a frame out of place", func(c *protocol.Conn) { c.Receive(kit.Pong(nil)) }},
	} {
		conn := ready(t, protocol.Options{})
		conn.Receive(kit.SessionTerminated())
		c.after(conn)
		_, err := conn.Execute(protocol.ExecuteMql{MQL: "FROM [A].[B]"})
		notice, ok := err.(*protocol.ServerError)
		if !ok || notice.Class != protocol.ClassCancellation || notice.Code != "SESSION_TERMINATED" || notice.HasSessionState {
			t.Errorf("a statement after the notice and %s: %v", c.name, err)
			continue
		}
		if _, err := conn.Reset(); err == nil || err.Error() != notice.Error() {
			t.Errorf("a reset after the notice and %s: %v", c.name, err)
		}
	}
}

func TestSessionTerminatedIsTheLastFrame(t *testing.T) {
	c := ready(t, protocol.Options{})
	pending := execute(t, c, "FROM [A].[B]")
	c.Receive(kit.SessionTerminated())
	var failed *protocol.ServerError
	for _, e := range c.TakeEvents() {
		if f, ok := e.(protocol.RequestFailed); ok && f.RequestID == pending {
			errors.As(f.Err, &failed)
		}
	}
	if failed == nil || failed.Code != "SESSION_TERMINATED" || c.Reusable() {
		t.Fatalf("the pending request: %v", failed)
	}
	var server *protocol.ServerError
	if _, err := c.Execute(protocol.ExecuteMql{MQL: "FROM [A].[B]"}); !errors.As(err, &server) || server.Code != "SESSION_TERMINATED" {
		t.Fatalf("a statement after the notice: %v", err)
	}
	c.Receive(kit.Pong(nil))
	if faultOf(t, c) != protocol.FaultGrammar {
		t.Fatal("a frame after SessionTerminated is out of place")
	}
}

func TestRowsBeforeTheirSchemaAndAfterTheEnd(t *testing.T) {
	c := ready(t, protocol.Options{})
	id := execute(t, c, "FROM [A].[B]")
	c.Receive(append(kit.ResultSchema(id, kit.IDSchema), kit.IDRow(id, 1)...))
	c.Receive(kit.ResultEnd(id, 0, false))
	events := c.TakeEvents()
	if len(events) != 3 {
		t.Fatalf("an answer with rows: %v", events)
	}
	if row := events[1].(protocol.RowReceived).Row; row.Value(0) != int32(1) || row.Name(0) != "Id" {
		t.Fatalf("the row: %v", row)
	}
	c.Receive(kit.IDRow(id, 2))
	if faultOf(t, c) != protocol.FaultCorrelation {
		t.Fatal("a row after the terminal frame names a request that awaits no answer")
	}
}

// TestAnErrorSaysWhetherACommitIsInDoubt reads the commit outcome of an Error answering a statement that asked for it,
// of one that did not, and of one that asked a server that does not know the flag.
func TestAnErrorSaysWhetherACommitIsInDoubt(t *testing.T) {
	tx := protocol.MustParseUUID("0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13")
	failure := func(t *testing.T, asks bool, frame func(id uint32) []byte) *protocol.ServerError {
		t.Helper()
		c := ready(t, protocol.Options{})
		id, err := c.Execute(protocol.ExecuteMql{MQL: "INSERT", Options: protocol.RequestOptions{ReportCommitOutcome: asks}})
		if err != nil {
			t.Fatal(err)
		}
		c.Receive(frame(id))
		for _, e := range c.TakeEvents() {
			if failed, ok := e.(protocol.ErrorReceived); ok {
				return failed.Frame.Err()
			}
		}
		t.Fatalf("no Error was read, and the connection is %s: %v", c.Phase(), c.Err())
		return nil
	}
	retryable := func(id uint32) []byte { return kit.Error(id, 0, protocol.ClassTransient, "WAL_FLUSH_FAILED", "failed") }
	unknown := failure(t, true, func(id uint32) []byte { return kit.WithOutcome(retryable(id), &tx) })
	if !unknown.OutcomeUnknown || unknown.TxID != tx || unknown.Retryable() || !unknown.Class.Retryable() {
		t.Fatalf("a commit in doubt read as %+v, retryable %t", unknown, unknown.Retryable())
	}
	known := failure(t, true, func(id uint32) []byte { return kit.WithOutcome(retryable(id), nil) })
	if known.OutcomeUnknown || known.TxID != (protocol.UUID{}) || !known.Retryable() {
		t.Fatalf("a failure that left nothing in doubt read as %+v, retryable %t", known, known.Retryable())
	}
	older := failure(t, true, func(id uint32) []byte {
		return kit.Error(id, 0, protocol.ClassUser, "MALFORMED_REQUEST", "ExecuteMql.flags")
	})
	if older.OutcomeUnknown || older.Code != "MALFORMED_REQUEST" {
		t.Fatalf("a server without the flag read as %+v", older)
	}
}

// TestAnOutcomeNobodyAskedForFaults refuses the two fields after the Error of a statement that did not set the flag.
func TestAnOutcomeNobodyAskedForFaults(t *testing.T) {
	c := ready(t, protocol.Options{})
	id := execute(t, c, "INSERT")
	c.Receive(kit.WithOutcome(kit.Error(id, 0, protocol.ClassUser, "UNIQUE_VIOLATION", "failed"), nil))
	if category := faultOf(t, c); category != protocol.FaultBody {
		t.Fatalf("faulted as %s", category)
	}
}

// TestAnAllZeroTransactionIsNeverNamed refuses it before anything is sent.
func TestAnAllZeroTransactionIsNeverNamed(t *testing.T) {
	c := ready(t, protocol.Options{})
	if _, err := c.Execute(protocol.ExecuteMql{MQL: "INSERT", Options: protocol.RequestOptions{TxID: &protocol.UUID{}}}); err == nil {
		t.Fatal("a statement named the all-zero transaction")
	}
	if out := c.TakeOutgoing(); len(out) != 0 {
		t.Fatalf("it wrote %x", out)
	}
}
