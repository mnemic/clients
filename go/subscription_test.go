// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"context"
	"errors"
	"io"
	"slices"
	"testing"
	"time"

	mnemic "mnemic.io/go"
	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

func subscriptionEnded(id string) []byte {
	body := append([]byte{byte(len(id)), 0}, id...)
	message := "Collection '[Shop].[Orders]' was dropped."
	body = append(body, byte(len(message)), 0)
	body = append(body, message...)
	body = append(body, byte(protocol.ClassUser), byte(len("COLLECTION_NOT_FOUND")))
	return protocol.AppendFrame(nil, protocol.OpSubscriptionEnded, append(body, "COLLECTION_NOT_FOUND"...))
}

// subscribe opens a connection to a scripted peer and subscribes, the peer answering with the MqlOk and the frames
// right behind it in one write.
func subscribe(t *testing.T, mutate func(*mnemic.Config), behind ...[]byte) (*mnemic.Conn, *peer, *mnemic.Subscription) {
	t.Helper()
	s := newFakeServer(t)
	conn, p := s.open(mutate)
	go func() {
		id, _ := p.expect(protocol.OpExecuteMql)
		p.send(append([][]byte{kit.SubscribeOk(id, "sub_1", protocol.SubscriptionChange)}, behind...)...)
	}()
	sub, err := conn.Subscribe(t.Context(), "SUBSCRIBE TO [Shop].[Orders]")
	if err != nil {
		t.Fatal(err)
	}
	return conn, p, sub
}

func next(t *testing.T, sub *mnemic.Subscription) (mnemic.Notification, error) {
	t.Helper()
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	return sub.Next(ctx)
}

// TestSubscriptionTheFirstPushFollowsTheMqlOk routes the subscription before the frame behind its MqlOk is read.
func TestSubscriptionTheFirstPushFollowsTheMqlOk(t *testing.T) {
	_, _, sub := subscribe(t, nil, kit.Change("sub_1", 7))
	n, err := next(t, sub)
	if err != nil || n.Kind != mnemic.SubscriptionChange || n.Key.Value != int32(7) || n.Collection != "[Shop].[Orders]" || n.ChangeType != mnemic.ChangeInsert || sub.ID() != "sub_1" {
		t.Fatalf("the first push: %+v %v", n, err)
	}
	if n.Time.UTC() != n.Time || n.Time.IsZero() {
		t.Fatalf("the commit's instant %v", n.Time)
	}
}

// TestSubscriptionClosedByTheApplicationEndsQuietly sends UNSUBSCRIBE, drops what was not read and ends without an
// error.
func TestSubscriptionClosedByTheApplicationEndsQuietly(t *testing.T) {
	_, p, sub := subscribe(t, nil, kit.Change("sub_1", 1), kit.Change("sub_1", 2))
	done := make(chan error, 1)
	go func() { done <- sub.Close(context.Background()) }()
	id, body := p.expect(protocol.OpExecuteMql)
	if string(body[9:9+len("UNSUBSCRIBE @id")]) != "UNSUBSCRIBE @id" {
		t.Fatalf("the close sent %q", body)
	}
	p.send(kit.MqlOk(id, 0, -1, ""))
	if err := <-done; err != nil {
		t.Fatal(err)
	}
	if _, err := next(t, sub); !errors.Is(err, io.EOF) || sub.Err() != nil {
		t.Fatalf("after Close: %v %v", err, sub.Err())
	}
	if err := sub.Close(t.Context()); err != nil {
		t.Fatalf("closing an ended subscription: %v", err)
	}
}

// TestSubscriptionEndedByTheServer reads every notification that came before SubscriptionEnded, then its error.
func TestSubscriptionEndedByTheServer(t *testing.T) {
	_, _, sub := subscribe(t, nil, kit.Change("sub_1", 1), kit.Change("sub_1", 2), subscriptionEnded("sub_1"))
	var keys []any
	var end error
	for n, err := range sub.All(t.Context()) {
		if err != nil {
			end = err
			break
		}
		keys = append(keys, n.Key.Value)
	}
	var e *mnemic.Error
	if len(keys) != 2 || !errors.As(end, &e) || e.Code != "COLLECTION_NOT_FOUND" || !errors.Is(sub.Err(), mnemic.ClassUser) {
		t.Fatalf("the notifications %v and the end %v", keys, end)
	}
}

// TestSubscriptionEndedByTheConnection reads every notification that came before the connection failed, then the
// failure; a reset ends a subscription quietly.
func TestSubscriptionEndedByTheConnection(t *testing.T) {
	_, p, sub := subscribe(t, nil, kit.Change("sub_1", 1))
	if _, err := next(t, sub); err != nil {
		t.Fatal(err)
	}
	p.send(kit.Change("sub_1", 2))
	_ = p.nc.Close()
	n, err := next(t, sub)
	if err != nil || n.Key.Value != int32(2) {
		t.Fatalf("the notification before the failure: %v %v", n, err)
	}
	var ce *mnemic.ConnectionError
	if _, err := next(t, sub); !errors.As(err, &ce) {
		t.Fatalf("the failure: %v", err)
	}

	conn, p, sub := subscribe(t, nil, kit.Change("sub_1", 1))
	go func() {
		id, _ := p.expect(protocol.OpResetSession)
		p.send(kit.ResetOk(id, 1))
	}()
	if err := conn.Reset(t.Context()); err != nil {
		t.Fatal(err)
	}
	if _, err := next(t, sub); !errors.Is(err, io.EOF) {
		t.Fatalf("a reset's end: %v", err)
	}
}

// TestSubscriptionBoundStopsTheConnectionReading holds unread notifications up to the bound, and then stops reading
// while no request awaits its answer, so a Pong behind them waits for the application to read.
func TestSubscriptionBoundStopsTheConnectionReading(t *testing.T) {
	conn, p, sub := subscribe(t, func(c *mnemic.Config) { c.SubscriptionBuffer = 2 })
	pinged := make(chan error, 1)
	go func() { pinged <- conn.Ping(context.Background()) }()
	_, echo := p.expect(protocol.OpPing)
	p.send(kit.Change("sub_1", 1), kit.Change("sub_1", 2), kit.Change("sub_1", 3), kit.Pong(echo))
	select {
	case <-pinged:
		t.Fatal("the Pong behind a full subscription was read")
	case <-time.After(100 * time.Millisecond):
	}
	for want := int32(1); want <= 3; want++ {
		if n, err := next(t, sub); err != nil || n.Key.Value != want {
			t.Fatalf("notification %d: %v %v", want, n, err)
		}
	}
	select {
	case err := <-pinged:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("the Pong was never read")
	}
}

// TestSubscriptionReadsPastItsBoundForAnAnswer reads on past the bound while a request awaits its answer, so the
// answer behind the notifications is not held up by them (conventions.md#subscriptions).
func TestSubscriptionReadsPastItsBoundForAnAnswer(t *testing.T) {
	conn, p, sub := subscribe(t, func(c *mnemic.Config) { c.SubscriptionBuffer = 2 })
	done := execAsync(context.Background(), conn, "INSERT INTO [Shop].[Orders] ([Id]: 9)")
	id, _ := p.expect(protocol.OpExecuteMql)
	p.send(kit.Change("sub_1", 1), kit.Change("sub_1", 2), kit.Change("sub_1", 3), kit.MqlOk(id, protocol.SessionSubscriptions, 1, ""))
	if a := await(t, done); a.err != nil {
		t.Fatal(a.err)
	}
	for want := int32(1); want <= 3; want++ {
		if n, err := next(t, sub); err != nil || n.Key.Value != want {
			t.Fatalf("notification %d: %v %v", want, n, err)
		}
	}
}

// TestSubscribeRefusesOtherStatements refuses, before sending it, a statement whose leading word is no SUBSCRIBE, and
// takes SUBSCRIBE in any case and past the comments and white space the lexer skips, on a connection, a lease and a
// pool alike.
func TestSubscribeRefusesOtherStatements(t *testing.T) {
	e := newEngine(t)
	conn, err := mnemic.ConnectConfig(t.Context(), e.config())
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	p := newPool(t, e, nil)
	lease, err := p.Acquire(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	defer lease.Release()
	subscribers := []struct {
		name      string
		subscribe func(context.Context, string, ...any) (*mnemic.Subscription, error)
	}{{"a connection", conn.Subscribe}, {"a lease", lease.Subscribe}, {"a pool", p.Subscribe}}
	refused := []string{"FROM [Shop].[Orders]", "-- SUBSCRIBE TO [Shop].[Orders]", "/* SUBSCRIBE */ FROM [Shop].[Orders]",
		"-- a note\rFROM [Shop].[Orders]", "SUBSCRIBED TO [Shop].[Orders]", "SUBSCRIBE1 TO [Shop].[Orders]",
		"UNSUBSCRIBE sub_1", "[SUBSCRIBE] TO [Shop].[Orders]", "", "SUBSCRIBE_ TO [Shop].[Orders]", "unsubscribe sub_1",
		"sub\u017fcribe TO [Shop].[Orders]", "SUBSCR\u0131BE TO [Shop].[Orders]",
		// White space MQL does not skip begins no word (conventions.md#a-statements-first-word), and neither does a
		// character another language's space test takes.
		"/* a note */\u3000subscribe TO [Shop].[Orders]", "\u00a0SUBSCRIBE TO [Shop].[Orders]", "\u0085SUBSCRIBE TO [Shop].[Orders]",
		"\u2028SUBSCRIBE TO [Shop].[Orders]", " \u2007SUBSCRIBE TO [Shop].[Orders]", "\u202fSUBSCRIBE TO [Shop].[Orders]",
		"\u001cSUBSCRIBE TO [Shop].[Orders]", "\u180eSUBSCRIBE TO [Shop].[Orders]", "\u200bSUBSCRIBE TO [Shop].[Orders]",
		"\ufeffSUBSCRIBE TO [Shop].[Orders]", "-- a note\u2028SUBSCRIBE TO [Shop].[Orders]", "-- a note\u0085SUBSCRIBE TO [Shop].[Orders]"}
	// The keyword in any case, past the six white space characters MQL skips (syntax.md#white-space) and comments a
	// CR, an LF or both end, whatever the comments hold.
	accepted := []string{"subscribe to [Shop].[Orders]", "Subscribe TO [Shop].[Orders]", "-- a note\rSUBSCRIBE TO [Shop].[Orders]",
		"-- a note\r\nsubscribe TO [Shop].[Orders]", " /* a /* nested */ note */\tSUBSCRIBE TO [Shop].[Orders]",
		"\v\f/*x*/sUbScRiBe TO [Shop].[Orders]", "SUBSCRIBE/* a note */TO [Shop].[Orders]", " SUBSCRIBE TO [Shop].[Orders]",
		"\t\n\v\f\r SUBSCRIBE TO [Shop].[Orders]", "/* \u3000 */subscribe TO [Shop].[Orders]", "-- \u00a0\nSUBSCRIBE TO [Shop].[Orders]"}
	for _, s := range subscribers {
		for _, mql := range refused {
			if _, err := s.subscribe(t.Context(), mql); err == nil || err.Error() != "mnemic: Subscribe runs a SUBSCRIBE statement; run any other statement with Exec" {
				t.Errorf("%s took %q: %v", s.name, mql, err)
			}
		}
		for _, mql := range accepted {
			sub, err := s.subscribe(t.Context(), mql)
			if err != nil {
				t.Errorf("%s refused %q: %v", s.name, mql, err)
				continue
			}
			if err := sub.Close(t.Context()); err != nil {
				t.Fatal(err)
			}
		}
	}
	// A pool refuses before it leases, so a statement that cannot subscribe neither waits for a connection nor fails
	// as an exhausted pool.
	full := newPool(t, e, func(c *mnemic.PoolConfig) {
		c.MaxConnections = 1
		c.AcquireTimeout = time.Minute
	})
	held, err := full.Acquire(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	defer held.Release()
	for _, mql := range refused {
		ctx, cancel := context.WithTimeout(t.Context(), time.Second)
		_, err := full.Subscribe(ctx, mql)
		cancel()
		if err == nil || err.Error() != "mnemic: Subscribe runs a SUBSCRIBE statement; run any other statement with Exec" {
			t.Errorf("a pool with no connection free answered %q with %v", mql, err)
		}
	}
	for _, text := range e.statements() {
		if slices.Contains(refused, text) {
			t.Errorf("a refused statement was sent: %q", text)
		}
	}
}

// TestPoolSubscriptionHoldsItsLease keeps the connection out of the pool while the subscription lives, and resets it
// back in once the subscription ended.
func TestPoolSubscriptionHoldsItsLease(t *testing.T) {
	e := newEngine(t)
	p := newPool(t, e, nil)
	sub, err := p.Subscribe(t.Context(), "SUBSCRIBE TO [Shop].[Orders]")
	if err != nil {
		t.Fatal(err)
	}
	if s := p.Stats(); s.Leased != 1 || s.Idle != 0 {
		t.Fatalf("a subscription's lease: %+v", s)
	}
	e.connection(0).write(kit.Change("sub_1", 5))
	if n, err := next(t, sub); err != nil || n.Key.Value != int32(5) {
		t.Fatalf("the push: %v %v", n, err)
	}
	if err := sub.Close(t.Context()); err != nil {
		t.Fatal(err)
	}
	eventually(t, "the lease's return", func() bool { return p.Stats().Leased == 0 && p.Stats().Idle == 1 })
	if e.resets.Load() != 1 {
		t.Fatalf("%d resets, want the lease's", e.resets.Load())
	}
	again, err := p.Subscribe(t.Context(), "SUBSCRIBE TO [Shop].[Orders]")
	if err != nil {
		t.Fatal(err)
	}
	_ = p.Close()
	if _, err := next(t, again); !errors.Is(err, io.EOF) {
		t.Fatalf("a subscription when its pool closed: %v", err)
	}
}
