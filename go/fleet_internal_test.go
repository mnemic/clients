// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/sha256"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"math/big"
	"net"
	"os"
	"runtime"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

// What a pool does with several servers beyond the kit's scenarios, against the same scripted servers.

const (
	takesWrites = `"tells": {"epoch": 7, "flags": ["writes", "reads", "staleReads", "outcomes"]}`
	onlyReads   = `"tells": {"epoch": 7, "flags": ["reads", "staleReads"], "writable": "a"}`
)

// following starts scripted servers, the members of a scenario's servers as JSON, and a pool for them.
func following(t *testing.T, url, servers string, change func(*PoolConfig)) (*groupPlayer, *Pool) {
	t.Helper()
	p := scripted(t, url, servers)
	return p, p.follow(change)
}

// scripted are scripted servers that do not run yet.
func scripted(t *testing.T, url, servers string) *groupPlayer {
	t.Helper()
	s := &scenarioOfGroups{URL: "tcp://app:secret@" + url}
	if err := json.Unmarshal([]byte("{"+servers+"}"), &s.Servers); err != nil {
		t.Fatal(err)
	}
	p := readGroups(t).player(t, s)
	p.short, p.timers = p.timers, defaultGroupTimes()
	p.frames["joined"] = hex.EncodeToString(kit.MqlOk(0, protocol.SessionJoinedTransaction, -1, ""))
	p.frames["subscribed"] = hex.EncodeToString(kit.SubscribeOk(0, "sub_1", protocol.SubscriptionChange))
	p.frames["no such database"] = hex.EncodeToString(kit.Error(0, 0, protocol.ClassUser, "UNKNOWN_DATABASE", "Unknown."))
	if busy, err := hex.DecodeString(p.frames["Transient/BUSY, nothing in doubt"]); err != nil {
		t.Fatal(err)
	} else {
		busy[9] = 1 // the session's state: the transaction goes on
		p.frames["Transient/BUSY, in the transaction"] = hex.EncodeToString(busy)
	}
	if strings.Contains(url, "direct=true") {
		// Such a connection asks for no word on the outcome, so an Error to it ends with its code: one byte less.
		for name, text := range p.frames {
			if strings.HasSuffix(name, ", nothing in doubt") || strings.HasSuffix(name, ", in the transaction") && !strings.HasPrefix(name, "done") {
				frame, err := hex.DecodeString(text)
				if err != nil {
					t.Fatal(err)
				}
				frame = frame[:len(frame)-1]
				binary.LittleEndian.PutUint32(frame, binary.LittleEndian.Uint32(frame)-1)
				p.frames[name] = hex.EncodeToString(frame)
			}
		}
	}
	return p
}

// hurried is p with the short times of the kit, for a test of what comes about once one of them is over. Every other
// test runs with the times of an application, so a busy machine ends none of its waits.
func (p *groupPlayer) hurried() *groupPlayer {
	p.timers = p.short
	return p
}

// follow starts the servers and a pool for them.
func (p *groupPlayer) follow(change func(*PoolConfig)) *Pool {
	p.Helper()
	cfg := p.start()
	if change != nil {
		change(cfg)
	}
	pool, err := NewPoolConfig(cfg)
	if err != nil {
		p.Fatal(err)
	}
	p.Cleanup(func() { _ = pool.Close() })
	return pool
}

func (s *scriptedServer) words() []string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return slices.Clone(s.received)
}

// lastQuestion is the last question about a transaction the server received.
func (s *scriptedServer) lastQuestion() string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.question
}

func (s *scriptedServer) open() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return len(s.conns)
}

func soon(t *testing.T, what string, condition func() bool) {
	t.Helper()
	for end := time.Now().Add(5 * time.Second); !condition(); time.Sleep(time.Millisecond) {
		if time.Now().After(end) {
			t.Fatalf("%s never came about", what)
		}
	}
}

// clientGoroutines are the stacks of the goroutines that run this module's code, but for the test's own and those of the
// scripted servers.
func clientGoroutines() []string {
	buf := make([]byte, 4<<20)
	var left []string
	for _, stack := range strings.Split(string(buf[:runtime.Stack(buf, true)]), "\n\n") {
		if strings.Contains(stack, "mnemic.io/go.(*") && !strings.Contains(stack, "_test.go") {
			left = append(left, stack)
		}
	}
	return left
}

// countingSockets is cfg with a dialer that counts the sockets that are open.
func countingSockets(cfg *PoolConfig, open *atomic.Int32) *PoolConfig {
	own := *cfg
	own.DialContext = func(ctx context.Context, network, address string) (net.Conn, error) {
		nc, err := (&net.Dialer{}).DialContext(ctx, network, address)
		if err != nil {
			return nil, err
		}
		open.Add(1)
		return &countedConn{Conn: nc, open: open}, nil
	}
	return &own
}

type countedConn struct {
	net.Conn
	open *atomic.Int32
	once sync.Once
}

func (c *countedConn) Close() error {
	// Counted first, since the client's reader ends, and Close may return, as soon as the socket is closed.
	c.once.Do(func() { c.open.Add(-1) })
	return c.Conn.Close()
}

func TestAClosedPoolLeavesNoGoroutineAndNoConnection(t *testing.T) {
	for name, work := range map[string]func(ctx context.Context, p *groupPlayer, pool *Pool){
		"after statements": func(ctx context.Context, p *groupPlayer, pool *Pool) {
			for range 3 {
				_, _ = pool.Exec(ctx, "WORK")
				if rows, err := pool.Query(ctx, "ROWS", RequestOptions{Reads: ReadsReadOnly}); err == nil {
					_ = rows.Close()
				}
			}
		},
		"while calls wait": func(ctx context.Context, p *groupPlayer, pool *Pool) {
			p.change(map[string]*groupTells{"a": {Epoch: 8, Flags: []string{"reads"}}})
			for range 4 {
				go func() { _, _ = pool.Exec(ctx, "WORK") }()
			}
			time.Sleep(20 * time.Millisecond)
		},
		"while a COMMIT is settled": func(ctx context.Context, p *groupPlayer, pool *Pool) {
			go func() {
				_ = pool.RunTx(ctx, TxOptions{}, func(*Tx) error { return nil })
			}()
			soon(p.T, "the question", func() bool { return slices.Contains(p.servers["a"].words(), "SHOW") })
		},
		"at once": func(context.Context, *groupPlayer, *Pool) {},
		"while a subscription lives": func(ctx context.Context, p *groupPlayer, pool *Pool) {
			if _, err := pool.Subscribe(ctx, "SUBSCRIBE TO x"); err != nil {
				p.Error(err)
			}
		},
	} {
		t.Run(name, func(t *testing.T) {
			p := scripted(t, "{a},{b},{c}/shop", `"a": {`+takesWrites+`, "answers": {"COMMIT": ["(close)"], "SHOW": [], "SUBSCRIBE": ["subscribed"]}},
				"b": {`+onlyReads+`}, "c": {"silent": true}`).hurried()
			pool := p.follow(nil)
			_ = pool.Close()
			p.asksAtOnce = true
			var open atomic.Int32
			cfg := countingSockets(pool.cfg, &open)
			cfg.SettleTimeout = 30 * time.Second
			pool, err := NewPoolConfig(cfg)
			if err != nil {
				t.Fatal(err)
			}
			soon(t, "the servers", func() bool { return pool.Servers()[0].State == ServerNew || pool.Servers()[0].State == ServerUp })
			ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
			defer cancel()
			if _, err := pool.Exec(ctx, "WORK"); err != nil {
				t.Fatal(err)
			}
			work(ctx, p, pool)
			began := time.Now()
			if err := pool.Close(); err != nil {
				t.Error(err)
			}
			if took := time.Since(began); took > time.Second {
				t.Errorf("Close took %v", took)
			}
			if n := open.Load(); n != 0 {
				t.Errorf("%d sockets are open once Close returned", n)
			}
			for name, s := range p.servers {
				if n := s.openAfter(time.Second); n != 0 {
					t.Errorf("%d connections to %s are open", n, name)
				}
			}
			var left []string
			for end := time.Now().Add(time.Second); ; time.Sleep(time.Millisecond) {
				if left = clientGoroutines(); len(left) == 0 || time.Now().After(end) {
					break
				}
			}
			for _, stack := range left {
				t.Errorf("a goroutine is left:\n%s", stack)
			}
			if _, err := pool.Exec(ctx, "WORK"); !errors.Is(err, ErrPoolClosed) {
				t.Errorf("the closed pool answered %v", err)
			}
		})
	}
}

func TestAContextThatEndsUnderACommitLeavesItsOutcomeInDoubt(t *testing.T) {
	_, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {"COMMIT": []}}`, func(cfg *PoolConfig) { cfg.CancelGrace = 30 * time.Millisecond })
	ctx, cancel := context.WithCancel(context.Background())
	runs := 0
	err := pool.RunTx(ctx, TxOptions{}, func(*Tx) error {
		runs++
		time.AfterFunc(30*time.Millisecond, cancel)
		return nil
	})
	var unknown *TxOutcomeUnknownError
	if !errors.As(err, &unknown) || unknown.TxID == (UUID{}) || runs != 1 {
		t.Fatalf("RunTx returned %v after %d runs", err, runs)
	}
	if !errors.Is(err, context.Canceled) {
		t.Errorf("%v does not say that the context ended", err)
	}
}

func TestAContextThatEndsWhileACommitIsSettledLeavesItsOutcomeInDoubt(t *testing.T) {
	p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {"COMMIT": ["(close)"], "SHOW": []}}`, nil)
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	go func() {
		for !slices.Contains(p.servers["a"].words(), "SHOW") {
			time.Sleep(time.Millisecond)
		}
		cancel()
	}()
	err := pool.RunTx(ctx, TxOptions{}, func(*Tx) error { return nil })
	var unknown *TxOutcomeUnknownError
	if !errors.As(err, &unknown) || unknown.TxID == (UUID{}) || !errors.Is(err, context.Canceled) {
		t.Errorf("RunTx returned %v", err)
	}
}

func TestAContextEndsEveryWait(t *testing.T) {
	type called struct{}
	for name, c := range map[string]struct {
		servers string
		change  func(*PoolConfig)
		before  func(*Pool)
	}{
		"for a server that takes writes": {servers: `"a": {"tells": {"epoch": 7, "flags": ["reads"]}}`},
		"for a server that answers":      {servers: `"a": {"silent": true}`},
		"for a connection to open": {servers: `"a": {` + takesWrites + `}`, change: func(cfg *PoolConfig) {
			cfg.DialContext = func(ctx context.Context, network, address string) (net.Conn, error) {
				if ctx.Value(called{}) != nil {
					<-ctx.Done()
					return nil, &net.OpError{Op: "dial", Net: network, Err: os.ErrDeadlineExceeded}
				}
				return (&net.Dialer{}).DialContext(ctx, network, address)
			}
		}},
		"for a connection to come back": {servers: `"a": {` + takesWrites + `}`, change: func(cfg *PoolConfig) { cfg.MaxConnections = 1 },
			before: func(pool *Pool) {
				lease, err := pool.Acquire(context.Background())
				if err != nil {
					t.Error(err)
					return
				}
				time.AfterFunc(500*time.Millisecond, lease.Release)
			}},
	} {
		t.Run(name, func(t *testing.T) {
			_, pool := following(t, "{a}/shop", c.servers, c.change)
			if c.before != nil {
				c.before(pool)
			}
			ctx, cancel := context.WithTimeout(context.WithValue(context.Background(), called{}, true), 60*time.Millisecond)
			defer cancel()
			began := time.Now()
			_, err := pool.Exec(ctx, "WORK")
			if took := time.Since(began); took > 400*time.Millisecond {
				t.Errorf("the wait went on for %v", took)
			}
			canceled := new(CanceledError)
			if !errors.Is(err, context.DeadlineExceeded) || !errors.As(err, &canceled) || canceled.Outcome != OutcomeNotSent {
				t.Errorf("the wait ended with %v", err)
			}
		})
	}
}

// almostOver is a context whose deadline passed, and that did not end yet.
type almostOver struct{ context.Context }

func (almostOver) Deadline() (time.Time, bool) { return time.Now().Add(-time.Millisecond), true }

// The dialer looks at the deadline of a context by itself, and may see it pass a moment before the context ends. That is
// the caller's deadline all the same, and says nothing of the server.
func TestADeadlineTheDialerSeesFirst(t *testing.T) {
	late := errors.New("the dialer was not asked")
	var one Config
	dial := func(cfg *PoolConfig) {
		cfg.DialContext = func(ctx context.Context, network, address string) (net.Conn, error) {
			if ctx.Value(almostOver{}) == nil {
				return (&net.Dialer{}).DialContext(ctx, network, address)
			}
			late = &net.OpError{Op: "dial", Net: network, Err: os.ErrDeadlineExceeded}
			return nil, late
		}
		one = cfg.Config
	}
	_, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`}`, dial)
	lease, err := pool.Acquire(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	defer lease.Release()
	soon(t, "the server", func() bool { return pool.Servers()[0].State == ServerUp })
	ctx := almostOver{context.WithValue(t.Context(), almostOver{}, true)}
	if _, err := pool.Exec(ctx, "WORK"); !errors.Is(err, context.DeadlineExceeded) || !errors.As(err, new(*CanceledError)) {
		t.Errorf("the call ended with %v", err)
	}
	if s := pool.Servers()[0]; s.State != ServerUp || s.LastFailure != "" {
		t.Errorf("the caller's deadline is held against the server: %v", s)
	}
	if _, err := ConnectConfig(ctx, &one); !errors.Is(err, context.DeadlineExceeded) || !errors.Is(err, late) || errors.Is(err, ErrTimeout) {
		t.Errorf("Connect ended with %v", err)
	}
}

// Whoever hears that the time is over goes on by what the context itself says, so that has to say it too by then.
func TestATimeThatIsOverHasEndedItsContext(t *testing.T) {
	ends, cancel := context.WithCancel(t.Context())
	defer time.AfterFunc(20*time.Millisecond, cancel).Stop()
	if ctx := (almostOver{ends}); endOf(ctx) == nil || ctx.Err() == nil {
		t.Errorf("the time was over before its context ended")
	}
}

func TestTheAgeOfATransactionIsNeverTooShort(t *testing.T) {
	wall := time.Date(2026, 1, 1, 12, 0, 0, 0, time.UTC)
	begun := moment{steady: 5 * time.Second, wall: wall}
	for name, c := range map[string]struct {
		now  moment
		want time.Duration
	}{
		"both clocks agree":                      {moment{8 * time.Second, wall.Add(3 * time.Second)}, 3 * time.Second},
		"the machine slept":                      {moment{8 * time.Second, wall.Add(2 * time.Hour)}, 2 * time.Hour},
		"the wall clock was set back":            {moment{8 * time.Second, wall.Add(-time.Hour)}, 3 * time.Second},
		"the wall clock was set back and before": {moment{5 * time.Second, wall.Add(-time.Hour)}, 0},
	} {
		if got := c.now.since(begun); got != c.want {
			t.Errorf("%s: the age is %v, want %v", name, got, c.want)
		}
	}
	// A moment's wall clock carries no monotonic reading, which would make the two clocks one.
	f := newFleet((&PoolConfig{Config: Config{Host: "a.test", Port: 5150}}).resolved(), nil)
	defer f.close(func() {})
	if now := f.moment().wall; strings.Contains(now.String(), "m=") {
		t.Errorf("the wall clock says %v", now)
	}
}

func TestALostCommitOlderThanADayIsNotAskedAbout(t *testing.T) {
	p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {"COMMIT": ["(close)"], "SHOW": ["schema of an outcome", "committed", "end of rows"]}}`, nil)
	var slept atomic.Int64
	pool.f.wall = func() time.Time { return time.Now().Round(0).Add(time.Duration(slept.Load())) }
	err := pool.RunTx(context.Background(), TxOptions{}, func(*Tx) error {
		slept.Store(int64(25 * time.Hour))
		return nil
	})
	if !errors.As(err, new(*TxOutcomeUnknownError)) {
		t.Errorf("RunTx returned %v", err)
	}
	if words := p.servers["a"].words(); slices.Contains(words, "SHOW") {
		t.Errorf("the server received %v", words)
	}
}

func TestAServerThatFallsSilentUnderAStatementIsFoundOut(t *testing.T) {
	p := scripted(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {"WORK": ["(deaf)"]}}`).hurried()
	pool := p.follow(nil)
	began := time.Now()
	_, err := pool.Exec(context.Background(), "WORK")
	if !errors.As(err, new(*TxOutcomeUnknownError)) || !errors.Is(err, ErrTimeout) {
		t.Errorf("Exec returned %v", err)
	}
	if took := time.Since(began); took > 3*time.Second {
		t.Errorf("it took %v", took)
	}
}

// A process that stood still finds its timers due and its socket unread, and says nothing of the server before its reader
// had time to run.
func TestAPauseOfTheProcessIsNoSilenceOfTheServer(t *testing.T) {
	is := func(moment int64) func() int64 { return func() int64 { return moment } }
	left := int64(0)
	ticks := func(s *silence, from, reading int64, n int) (over int) {
		for i := 1; i <= n; i++ {
			if s.over(is(from+int64(i)*s.step), is(lastMove(reading, left))) {
				return i
			}
		}
		return 0
	}
	s := &silence{step: 100, last: 1000}
	if n := ticks(s, 1000, 900, 20); n != silenceSteps {
		t.Errorf("a server that sends nothing is silent after %d steps", n)
	}
	s = &silence{step: 100, last: 1000}
	if s.over(is(1100), is(900)) || s.over(is(60_000), is(900)) {
		t.Error("a pause of a minute made the server silent")
	}
	if n := ticks(s, 60_000, 900, 20); n != silenceSteps-2 {
		t.Errorf("after a pause the server is silent after %d more steps", n)
	}
	s = &silence{step: 100, last: 1000}
	if ticks(s, 1000, 900, 8) != 0 || ticks(s, 1800, 1850, 9) != 0 {
		t.Error("what arrived did not begin the silence anew")
	}
	s = &silence{step: 100, last: 1000}
	if ticks(s, 1000, 900, 8) != 0 || s.over(is(1900), is(lastMove(notReading, 1850))) || ticks(s, 1900, 1950, 9) != 0 {
		t.Error("an application that took no rows made the server silent")
	}
	s = &silence{step: 100, last: 1000}
	if ticks(s, 1000, 900, 8) != 0 {
		t.Error("the server is silent too soon")
	}
	left = 1850
	if ticks(s, 1800, 900, 9) != 0 {
		t.Error("bytes that left did not begin the silence anew")
	}
}

// A step looks at the time and at what moved, one after the other. What moves between the two looks counts at the next step.
func TestAByteThatMovesWithinAStepIsCounted(t *testing.T) {
	s := &silence{step: 100, last: 1000}
	now, moved := int64(1000), int64(900)
	for i := range 3 * silenceSteps {
		now += s.step
		looks := 0
		look := func(at *int64) func() int64 {
			return func() int64 {
				seen := *at
				if looks++; looks == 1 {
					moved = now + 1
					now += 2
				}
				return seen
			}
		}
		if s.over(look(&now), look(&moved)) {
			t.Fatalf("the server is silent at step %d, and a byte moved in each", i+1)
		}
	}
}

func TestAReaderThatTakesItsTimeLosesNoConnection(t *testing.T) {
	// Every row is over the budget, so the client reads no Pong while the application holds a row.
	p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {"ROWS": ["schema", "row", "row", "row", "row", "end of rows"]}}`, func(cfg *PoolConfig) {
		cfg.RowBufferBytes = 1
	})
	p.timers.Heartbeat, p.timers.pong = 20*time.Millisecond, 40*time.Millisecond
	rows, err := pool.Query(context.Background(), "ROWS")
	if err != nil {
		t.Fatal(err)
	}
	n := 0
	for rows.Next() {
		n++
		time.Sleep(120 * time.Millisecond)
	}
	if rows.Err() != nil || n != 4 {
		t.Errorf("%d rows, then %v", n, rows.Err())
	}
}

func TestOneConnectionAmongSeveralServers(t *testing.T) {
	p, pool := following(t, "{b},{a}/shop?reads=read-only&staleness=5s", `"a": {`+takesWrites+`}, "b": {`+onlyReads+`}`, nil)
	_ = pool.Close()
	ctx := context.Background()
	cfg := pool.cfg.Config
	reader, err := ConnectConfig(ctx, &cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer reader.Close()
	if reader.Server() != p.servers["b"].address {
		t.Errorf("the reads run on %v", reader.Server())
	}
	if got := reader.Config(); len(got.Addresses) != 2 || got.Password != "secret" {
		t.Errorf("its configuration names %v", got.Addresses)
	}
	rows, err := reader.Query(ctx, "ROWS")
	if err != nil {
		t.Fatal(err)
	}
	for rows.Next() {
	}
	if _, err := reader.Exec(ctx, "WORK"); err != nil {
		t.Fatal(err)
	}
	if want := []any{map[string]any{"maxStalenessMs": numeral(5000), "minPosition": nil}, nil}; fmt.Sprint(p.servers["b"].declared) != fmt.Sprint(want) {
		t.Errorf("the reader was sent %v, want %v", p.servers["b"].declared, want)
	}
	cfg.Reads, cfg.url.reads = ReadsWritable, ReadsDefault
	writer, err := ConnectConfig(ctx, &cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer writer.Close()
	if writer.Server() != p.servers["a"].address {
		t.Errorf("the writes run on %v", writer.Server())
	}
	soon(t, "the end of what found the servers", func() bool { return p.servers["a"].open() == 1 && p.servers["b"].open() == 1 })
}

func TestALeaseForReads(t *testing.T) {
	p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {"WORK": ["position 7, current", "done"]}}, "b": {`+onlyReads+`}`, nil)
	ctx := context.Background()
	if result, err := pool.Exec(ctx, "WORK"); err != nil || result.Position == "" || result.Position != pool.Position() {
		t.Fatalf("Exec returned the position %q and %v, and the pool's is %q", result.Position, err, pool.Position())
	}
	lease, err := pool.AcquireRead(ctx, RequestOptions{Reads: ReadsReadOnly, Staleness: 3 * time.Second})
	if err != nil {
		t.Fatal(err)
	}
	defer lease.Release()
	if at, _ := lease.Server(); at != p.servers["b"].address {
		t.Errorf("the lease is for %v", at)
	}
	for _, args := range [][]any{nil, {RequestOptions{Staleness: NoStaleness}}, {RequestOptions{Reads: ReadsWritable}}} {
		rows, err := lease.Query(ctx, "ROWS", args...)
		if err != nil {
			t.Fatal(err)
		}
		if err := rows.Close(); err != nil {
			t.Fatal(err)
		}
	}
	tx, err := lease.Begin(ctx, "")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := tx.Query(ctx, "ROWS", RequestOptions{Reads: ReadsReadOnly}); err == nil || !strings.Contains(err.Error(), "transaction") {
		t.Errorf("a transaction's statement chose where to read: %v", err)
	}
	if rows, err := tx.Query(ctx, "ROWS"); err != nil {
		t.Error(err)
	} else {
		_ = rows.Close()
	}
	bounds := func(staleness int, position any) any {
		return map[string]any{"maxStalenessMs": numeral(staleness), "minPosition": position}
	}
	if want := []any{bounds(3000, numeral(7)), bounds(0, nil), nil, nil, nil}; fmt.Sprint(p.servers["b"].declared) != fmt.Sprint(want) {
		t.Errorf("the reader was sent %v, want %v", p.servers["b"].declared, want)
	}
}

func TestAPositionThatIsNotOfTheGroupIsRefusedUnsent(t *testing.T) {
	p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`}`, nil)
	ctx := context.Background()
	lease, err := pool.Acquire(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer lease.Release()
	for _, after := range []string{"7", "00000000-0000-4000-8000-000000000002:7:shop", "00000000-0000-4000-8000-000000000001:7:other"} {
		options := RequestOptions{Reads: ReadsNearest, After: after}
		_, pooled := pool.Query(ctx, "ROWS", options)
		_, leased := lease.Query(ctx, "ROWS", options)
		_, acquired := pool.AcquireRead(ctx, options)
		for _, err := range []error{pooled, leased, acquired} {
			if kind, _ := ErrorType(err); kind != "Refused" {
				t.Errorf("%s: %v", after, err)
			}
		}
	}
	if words := p.servers["a"].words(); len(words) != 0 {
		t.Errorf("the server received %v", words)
	}
}

func TestAnErrorWithoutAServerNamesEachServer(t *testing.T) {
	p, pool := following(t, "{a},{b},{c}/shop", `"a": {"tells": {"epoch": 7, "flags": ["reads"], "reason": "MAINTENANCE"}}, "b": {"dead": true},
		"c": {"tells": {"epoch": 7, "flags": ["reads"]}}`, func(cfg *PoolConfig) { cfg.SelectTimeout = 150 * time.Millisecond })
	_, err := pool.Exec(context.Background(), "WORK")
	var none *NoServerError
	if !errors.As(err, &none) {
		t.Fatalf("Exec returned %v", err)
	}
	if none.Code != NoWritableServer || none.Class() != ClassTransient || !none.Retryable() || !none.NothingSent || len(none.Servers) != 3 || none.Waited < 150*time.Millisecond {
		t.Errorf("the error is %+v", none)
	}
	a, b, c := p.servers["a"].address, p.servers["b"].address, p.servers["c"].address
	want := fmt.Sprintf("mnemic: no server takes writes: %s reads only (MAINTENANCE), %s did not answer (connection refused, 0 s ago), %s reads only. Waited %s. Nothing was sent.", a, b, c, seconds(none.Waited))
	if err.Error() != want {
		t.Errorf("the error says\n%s\nwant\n%s", err, want)
	}
	if printed := fmt.Sprintf("%v %+v %#v %+v", err, none, none, pool.Servers()); strings.Contains(printed, "secret") {
		t.Errorf("the password is in %s", printed)
	}
	if kind, code := ErrorType(err); kind != "NoServer" || code != "" {
		t.Errorf("its error.type is %s, with the code %q", kind, code)
	}
}

func TestTheServersAPoolKnows(t *testing.T) {
	seen := make(chan []Server, 64)
	p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`}, "b": {"tells": {"epoch": 7, "flags": ["reads", "staleReads"], "stalenessMs": 40, "writable": "a"}}`, func(cfg *PoolConfig) {
		cfg.OnServersChanged = func(servers []Server) {
			seen <- servers
			panic("an observer's own fault")
		}
	})
	if _, err := pool.Exec(context.Background(), "WORK"); err != nil {
		t.Fatal(err)
	}
	measured := func() bool {
		servers := pool.Servers()
		return len(servers) == 2 && servers[0].RoundTrip > 0 && servers[1].RoundTrip > 0
	}
	soon(t, "two servers' round trips", measured)
	servers := pool.Servers()
	for i := range servers {
		servers[i].RoundTrip = 0
	}
	want := []Server{
		{ID: "a", Address: p.servers["a"].address, State: ServerUp, TakesWrites: true, Reported: true, Epoch: 7},
		{ID: "b", Address: p.servers["b"].address, State: ServerUp, Reported: true, Epoch: 7, Staleness: 40 * time.Millisecond},
	}
	if !slices.Equal(servers, want) {
		t.Errorf("the pool knows %+v, want %+v", servers, want)
	}
	p.change(map[string]*groupTells{"b": {Epoch: 8, Flags: []string{"writes"}}})
	for deadline := time.After(5 * time.Second); ; {
		select {
		case servers := <-seen:
			if len(servers) == 2 && servers[1].TakesWrites {
				return
			}
		case <-deadline:
			t.Fatal("OnServersChanged was not told that b takes writes")
		}
	}
}

func TestWhatBecameOfATransaction(t *testing.T) {
	p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {"SHOW": [["(close)"], ["schema of an outcome", "committed", "end of rows"], ["schema of an outcome", "unknown", "end of rows"]]}}`, nil)
	p.asksAtOnce = true
	ctx, id := context.Background(), UUID{0x01, 0x93, 0xf2, 0xa1, 0x7b, 0x5c, 0x7d, 0x11, 0x8e, 0x2a, 0x91, 0xb7, 0xc4, 0xd0, 0x5f, 0x13}
	got, err := pool.TransactionOutcome(ctx, id, time.Second)
	if want := (TransactionOutcome{Outcome: TxCommitted, Position: "00000000-0000-4000-8000-000000000001:42:shop"}); err != nil || got != want {
		t.Errorf("the outcome is %+v and %v, want %+v", got, err, want)
	}
	got, err = pool.TransactionOutcome(ctx, id, time.Second)
	if want := (TransactionOutcome{Outcome: TxOutcomeUnknown, Reason: "RECORD_EXPIRED"}); err != nil || got != want {
		t.Errorf("the outcome is %+v and %v, want %+v", got, err, want)
	}
	var slept atomic.Int64
	pool.f.wall = func() time.Time { return time.Now().Round(0).Add(time.Duration(slept.Add(int64(time.Minute)))) }
	if _, err := pool.TransactionOutcome(ctx, id, 24*time.Hour); err != nil {
		t.Error(err)
	}
	if asked := p.servers["a"].lastQuestion(); strings.Contains(asked, "AGE") {
		t.Errorf("a transaction older than a day was asked about with %s", asked)
	}
	for _, age := range []time.Duration{-1, 25 * time.Hour} {
		if _, err := pool.TransactionOutcome(ctx, id, age); err == nil {
			t.Errorf("the age %v was taken", age)
		}
	}
}

func TestABatchAmongSeveralServers(t *testing.T) {
	batch := []BatchStatement{{MQL: "INSERT"}, {MQL: "INSERT"}}
	for name, c := range map[string]struct {
		answers  string
		outcome  string
		received []string
	}{
		"refused for a moment":        {`"INSERT": [["Transient/BUSY, nothing in doubt"], ["done"]]`, "success", []string{"BEGIN", "INSERT", "INSERT", "BEGIN", "INSERT", "INSERT", "COMMIT"}},
		"cut before its COMMIT":       {`"INSERT": [["(close)"], ["done"]]`, "success", []string{"BEGIN", "INSERT", "BEGIN", "INSERT", "INSERT", "COMMIT"}},
		"a conflict":                  {`"INSERT": ["Conflict/WRITE_CONFLICT, nothing in doubt"]`, "Conflict/WRITE_CONFLICT", []string{"BEGIN", "INSERT", "INSERT"}},
		"a COMMIT that got no answer": {`"COMMIT": ["(close)"]`, "unknown", []string{"BEGIN", "INSERT", "INSERT", "COMMIT"}},
	} {
		t.Run(name, func(t *testing.T) {
			p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {`+c.answers+`}}`, nil)
			_, err := pool.Batch(context.Background(), batch, BatchOptions{})
			if got := outcomeOf(err); got != c.outcome {
				t.Errorf("the batch gave %s, want %s", got, c.outcome)
			}
			if got := p.servers["a"].words(); !slices.Equal(got, c.received) {
				t.Errorf("the server received %v, want %v", got, c.received)
			}
		})
	}
}

// A batch that ends its transaction itself. The end of the connection leaves no transaction to name where a COMMIT among the
// statements is lost, or the last one in a transaction the session only joined; and none of it is sent again.
func TestABatchWithACommitOfItsOwnAmongSeveralServers(t *testing.T) {
	for name, c := range map[string]struct {
		answers  string
		batch    []BatchStatement
		doubt    bool
		received []string
	}{
		"its own COMMIT got no answer": {`"COMMIT": ["(close)"]`,
			[]BatchStatement{{MQL: "INSERT"}, {MQL: "COMMIT"}, {MQL: "BEGIN TRANSACTION"}, {MQL: "INSERT"}}, true, []string{"BEGIN", "INSERT", "COMMIT"}},
		"the statement in front of its own COMMIT got none, so that COMMIT was never written": {`"INSERT": ["(close)"]`,
			[]BatchStatement{{MQL: "INSERT"}, {MQL: "COMMIT"}}, false, []string{"BEGIN", "INSERT"}},
		"the last COMMIT, in a transaction it joined, got none": {`"JOIN": ["joined"], "COMMIT": [["done, no transaction"], ["(close)"]]`,
			[]BatchStatement{{MQL: "INSERT"}, {MQL: "COMMIT"}, {MQL: "JOIN TRANSACTION @id"}}, true, []string{"BEGIN", "INSERT", "COMMIT", "JOIN", "COMMIT"}},
		"its own COMMIT was answered, and not the BEGIN behind it": {`"BEGIN": [["began"], ["(close)"]]`,
			[]BatchStatement{{MQL: "INSERT"}, {MQL: "COMMIT"}, {MQL: "BEGIN TRANSACTION"}}, false, []string{"BEGIN", "INSERT", "COMMIT", "BEGIN"}},
	} {
		t.Run(name, func(t *testing.T) {
			p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {`+c.answers+`}}`, nil)
			_, err := pool.Batch(context.Background(), c.batch, BatchOptions{})
			doubt := err != nil && strings.Contains(err.Error(), "outcome of the commit is unknown") && strings.Contains(err.Error(), "apply it twice")
			if !errors.As(err, new(*ConnectionError)) || errors.As(err, new(*TxOutcomeUnknownError)) || errors.As(err, new(*BatchError)) == c.doubt || doubt != c.doubt {
				t.Errorf("the batch gave %T %v", err, err)
			}
			if got := p.servers["a"].words(); !slices.Equal(got, c.received) {
				t.Errorf("the server received %v, want %v", got, c.received)
			}
		})
	}
}

// The caller's context stopped the batch, whatever comes of its statement then, so only the caller starts it again.
func TestABatchItsCallerStoppedIsNotSentAgain(t *testing.T) {
	stops := map[string]func() (context.Context, context.CancelFunc){
		"a deadline": func() (context.Context, context.CancelFunc) {
			return context.WithTimeout(context.Background(), 50*time.Millisecond)
		},
		"a cancellation": func() (context.Context, context.CancelFunc) {
			ctx, cancel := context.WithCancel(context.Background())
			time.AfterFunc(50*time.Millisecond, cancel)
			return ctx, cancel
		},
	}
	for name, end := range map[string]string{
		"no answer":                `[]`,
		"a connection that ends":   `[{"waitMs": 100}, "(close)"]`,
		"a refusal for the moment": `[{"waitMs": 100}, "Transient/BUSY, nothing in doubt"]`,
		"a session that ends":      `[{"waitMs": 100}, "SessionTerminated"]`,
	} {
		for stop, begin := range stops {
			t.Run(stop+" and then "+name, func(t *testing.T) {
				p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {"INSERT": [`+end+`, ["done"]]}}`,
					func(cfg *PoolConfig) { cfg.CancelGrace = 300 * time.Millisecond })
				ctx, cancel := begin()
				defer cancel()
				if _, err := pool.Batch(ctx, []BatchStatement{{MQL: "INSERT"}}, BatchOptions{}); err == nil {
					t.Error("the batch did not fail")
				}
				if got, want := p.servers["a"].words(), []string{"BEGIN", "INSERT"}; !slices.Equal(got, want) {
					t.Errorf("the server received %v, want %v", got, want)
				}
			})
		}
	}
}

// A read whose connection is there already leaves within the same millisecond as the client learned of the loss.
func TestACurrentAnswerRightAfterALostWriteEndsTheDoubt(t *testing.T) {
	p, pool := following(t, "{a},{b}/shop", `"a": {`+takesWrites+`, "answers": {"WORK": ["(close)"]}}, "b": {`+onlyReads+`, "answers": {"ROWS": ["schema", "position 9, current", "end of rows"]}}`, nil)
	read := func() string {
		rows, err := pool.Query(context.Background(), "ROWS", RequestOptions{Reads: ReadsReadOnly, Staleness: time.Minute})
		if err != nil {
			t.Fatal(err)
		}
		for rows.Next() {
		}
		if rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		b := p.servers["b"]
		b.mu.Lock()
		defer b.mu.Unlock()
		return fmt.Sprint(b.declared[len(b.declared)-1])
	}
	read()
	for range 10 {
		if _, err := pool.Exec(context.Background(), "WORK"); err == nil {
			t.Fatal("the write did not fail")
		}
		if got, want := read(), "map[maxStalenessMs:0 minPosition:<nil>]"; got != want {
			t.Fatalf("the read after the loss went out with %s, want %s", got, want)
		}
		if got, want := read(), "map[maxStalenessMs:60000 minPosition:9]"; got != want {
			t.Fatalf("the read after a current one went out with %s, want %s", got, want)
		}
	}
}

func TestASubscriptionStaysOnItsServer(t *testing.T) {
	p, pool := following(t, "{b}/shop", `"a": {`+takesWrites+`, "answers": {"SUBSCRIBE": ["subscribed"]}}, "b": {`+onlyReads+`}`, nil)
	ctx := context.Background()
	sub, err := pool.Subscribe(ctx, "SUBSCRIBE TO x")
	if err != nil {
		t.Fatal(err)
	}
	p.change(map[string]*groupTells{"b": {Epoch: 8, Flags: []string{"writes"}}})
	soon(t, "the change of who takes writes", func() bool {
		return slices.ContainsFunc(pool.Servers(), func(s Server) bool { return s.ID == "b" && s.TakesWrites })
	})
	select {
	case <-sub.Done():
		t.Fatalf("the subscription ended with %v", sub.Err())
	case <-time.After(50 * time.Millisecond):
	}
	p.servers["a"].mu.Lock()
	for c := range p.servers["a"].conns {
		_ = c.nc.Close()
	}
	p.servers["a"].mu.Unlock()
	<-sub.Done()
	if !errors.As(sub.Err(), new(*ConnectionError)) {
		t.Errorf("the subscription ended with %v", sub.Err())
	}
	time.Sleep(50 * time.Millisecond)
	if a, b := p.servers["a"].words(), p.servers["b"].words(); len(a) != 1 || len(b) != 0 {
		t.Errorf("the servers received %v and %v", a, b)
	}
}

func TestADatabaseAReaderDoesNotHaveYet(t *testing.T) {
	const refuses = `"refuses": {"session": "no such database"}`
	p, pool := following(t, "{a},{b}/shop", `"a": {`+takesWrites+`}, "b": {`+onlyReads+`, `+refuses+`}`, nil)
	rows, err := pool.Query(context.Background(), "ROWS", RequestOptions{Reads: ReadsReadOnly})
	if err != nil {
		t.Fatal(err)
	}
	_ = rows.Close()
	if a := p.servers["a"].words(); len(a) != 1 {
		t.Errorf("a received %v", a)
	}
	for _, s := range pool.Servers() {
		if s.State != ServerUp {
			t.Errorf("%v is %v", s, s.State)
		}
	}
	_, pool = following(t, "{a}/shop", `"a": {`+takesWrites+`, `+refuses+`}`, nil)
	began := time.Now()
	if _, err := pool.Exec(context.Background(), "WORK"); outcomeOf(err) != "User/UNKNOWN_DATABASE" || time.Since(began) > time.Second {
		t.Errorf("Exec returned %v after %v", err, time.Since(began))
	}
}

// The time to choose a server may end while a call waits for a place in a full pool. No server failed it then.
func TestTheTimeToChooseEndsInAFullPool(t *testing.T) {
	_, pool := following(t, "{a},{b}/shop", `"a": {`+takesWrites+`}, "b": {`+onlyReads+`}`, func(cfg *PoolConfig) {
		cfg.MaxConnections, cfg.AcquireTimeout, cfg.SelectTimeout = 1, 10*time.Second, 200*time.Millisecond
	})
	lease, err := pool.Acquire(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	defer lease.Release()
	_, err = pool.Exec(context.Background(), "WORK")
	full := new(PoolExhaustedError)
	if !errors.As(err, &full) || full.Address != pool.Servers()[0].Address.String() || full.Waited < 150*time.Millisecond || full.Waited > 5*time.Second {
		t.Errorf("the call failed with %v", err)
	}
}

// A group that turns out to be two refuses the calls that wait in a full pool too, and by its own name.
func TestAGroupThatSplitsRefusesACallInAFullPool(t *testing.T) {
	p := scripted(t, "{a},{b}/shop", `"a": {`+takesWrites+`}, "b": {}`)
	p.prepare = func(s *scriptedServer) { s.quiet = s.name == "b" }
	pool := p.follow(func(cfg *PoolConfig) { cfg.MaxConnections = 1 })
	lease, err := pool.Acquire(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	defer lease.Release()
	failed := make(chan error)
	go func() {
		_, err := pool.Exec(context.Background(), "WORK")
		failed <- err
	}()
	soon(t, "the call in the queue", func() bool {
		a := pool.f.allPools()[0]
		a.mu.Lock()
		defer a.mu.Unlock()
		return len(a.waiters) == 1
	})
	other := 2
	b := p.servers["b"]
	b.mu.Lock()
	b.quiet = false
	b.report = p.report("b", &groupTells{Group: &other, Epoch: 3, Flags: []string{"writes"}, Servers: &[]string{"b"}})
	for c := range b.conns {
		_ = c.nc.Close()
	}
	b.mu.Unlock()
	none := new(NoServerError)
	if err := <-failed; !errors.As(err, &none) || none.Code != ServersNotOneGroup {
		t.Errorf("the call failed with %v", err)
	}
}

// A server whose places stay taken says so to the call whose time is over, and is not taken for one that failed.
func TestAServerWhosePlacesStayTaken(t *testing.T) {
	const busy = `, "refuses": {"session": "Transient/BUSY"}`
	for name, c := range map[string]struct {
		url, servers string
		signIns      func(n int) bool
	}{
		"in a group":                 {"{a},{b}/shop", `"a": {` + takesWrites + busy + `}, "b": {` + onlyReads + `}`, func(n int) bool { return n > 3 }},
		"one server without a group": {"{a}/shop", `"a": {"refuses": {"session": "Transient/BUSY"}}`, func(n int) bool { return n == 1 }},
	} {
		t.Run(name, func(t *testing.T) {
			p, pool := following(t, c.url, c.servers, func(cfg *PoolConfig) { cfg.SelectTimeout = 300 * time.Millisecond })
			_, err := pool.Exec(context.Background(), "WORK")
			server := new(Error)
			if !errors.As(err, &server) || server.Code != "BUSY" {
				t.Errorf("the call failed with %v", err)
			}
			a := p.servers["a"]
			a.mu.Lock()
			refused := a.refused["session"]
			a.mu.Unlock()
			if !c.signIns(refused) {
				t.Errorf("the server was asked %d times", refused)
			}
			if words := a.words(); len(words) != 0 {
				t.Errorf("the server received %v", words)
			}
			if s := pool.Servers()[0]; name == "in a group" && (s.State != ServerUp || !s.TakesWrites || s.LastFailure != "") {
				t.Errorf("the server is %+v", s)
			}
		})
	}
}

func TestAFullPoolAndAtMostTwoOpenings(t *testing.T) {
	p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {"WORK": [{"waitMs": 60}, "done"]}}`, func(cfg *PoolConfig) {
		cfg.MaxConnections, cfg.AcquireTimeout = 6, 20*time.Millisecond
	})
	ctx := context.Background()
	if _, err := pool.Exec(ctx, "WORK"); err != nil {
		t.Fatal(err)
	}
	most := 0
	watched := make(chan struct{})
	stop := make(chan struct{})
	go func() {
		defer close(watched)
		for {
			select {
			case <-stop:
				return
			default:
				most = max(most, pool.Stats().Opening)
			}
		}
	}()
	errs := make(chan error, 6)
	for range 6 {
		go func() {
			_, err := pool.Exec(ctx, "WORK")
			errs <- err
		}()
	}
	for range 6 {
		if err := <-errs; err != nil {
			t.Error(err)
		}
	}
	close(stop)
	<-watched
	if most > 2 {
		t.Errorf("%d connections were being opened at once", most)
	}
	var leases []*Lease
	for range 6 {
		lease, err := pool.Acquire(ctx)
		if err != nil {
			t.Fatal(err)
		}
		leases = append(leases, lease)
	}
	var full *PoolExhaustedError
	if _, err := pool.Exec(ctx, "WORK"); !errors.As(err, &full) || full.Address != p.servers["a"].address.String() {
		t.Errorf("a full pool answered %v", err)
	}
	for _, lease := range leases {
		lease.Release()
	}
}

func TestOneServerWithoutAGroupIsLeftAlone(t *testing.T) {
	p := scripted(t, "{a}/shop", `"a": {"answers": {"WORK": [["Transient/BUSY"], ["done"]]}}`).hurried()
	pool := p.follow(nil)
	if _, err := pool.Exec(context.Background(), "WORK"); outcomeOf(err) != "Transient/BUSY" {
		t.Errorf("Exec returned %v", err)
	}
	if _, err := pool.Exec(context.Background(), "WORK"); err != nil {
		t.Error(err)
	}
	time.Sleep(3 * p.timers.Heartbeat)
	if n := p.servers["a"].open(); n != 1 {
		t.Errorf("the pool has %d connections, a watch among them", n)
	}
	if got := pool.Servers(); len(got) != 1 || got[0].Reported || pool.Position() != "" {
		t.Errorf("the pool knows %+v and the position %q", got, pool.Position())
	}
	if _, err := pool.Query(context.Background(), "ROWS", RequestOptions{Reads: ReadsNearest, After: "00000000-0000-4000-8000-000000000001:7:shop"}); err == nil {
		t.Error("a server without a group took a position")
	}
}

func TestNothingIsSentAgainToOneServerWithoutAGroup(t *testing.T) {
	p, pool := following(t, "{a}/shop", `"a": {"answers": {"ROWS": ["(close)"]}}`, nil)
	if rows, err := pool.Query(context.Background(), "ROWS", RequestOptions{Reads: ReadsNearest}); err == nil {
		for rows.Next() {
		}
		if rows.Err() == nil {
			t.Error("a query cut before its first row succeeded")
		}
	}
	if words := p.servers["a"].words(); len(words) != 1 {
		t.Errorf("the server received %v", words)
	}
}

func TestACallIsCarriedOnToAServerTheClientCannotReach(t *testing.T) {
	// b names a, which the client cannot reach, and takes a session there when it is not asked to be served by b.
	p, pool := following(t, "{b}/shop", `"a": {"dead": true}, "b": {`+onlyReads+`}`, nil)
	if _, err := pool.Exec(context.Background(), "WORK"); err != nil {
		t.Fatal(err)
	}
	s := p.servers["b"]
	s.mu.Lock()
	defer s.mu.Unlock()
	if len(s.asked) == 0 || slices.IndexFunc(s.asked, func(f protocol.Features) bool { return f&protocol.FeatureServedHere == 0 }) < 0 {
		t.Errorf("no session asked to be carried on: %v", s.asked)
	}
	for _, f := range s.asked {
		if f&protocol.FeatureServerGroup == 0 {
			t.Errorf("a session asked for no reports: %v", f)
		}
	}
}

func TestAForgottenServersConnectionsInUseAreWaitedFor(t *testing.T) {
	p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`}, "b": {`+onlyReads+`}`, nil)
	ctx := context.Background()
	lease, err := pool.AcquireRead(ctx, RequestOptions{Reads: ReadsReadOnly})
	if err != nil {
		t.Fatal(err)
	}
	p.change(map[string]*groupTells{"a": {Epoch: 8, Revision: new(2), Flags: []string{"writes"}, Servers: &[]string{"a"}}})
	soon(t, "the end of what is known of b", func() bool { return len(pool.Servers()) == 1 })
	if rows, err := lease.Query(ctx, "ROWS"); err != nil {
		t.Errorf("a statement on the forgotten server's connection: %v", err)
	} else if err := rows.Close(); err != nil {
		t.Error(err)
	}
	if got := pool.Stats(); got.Leased != 1 {
		t.Errorf("the pool counts %+v", got)
	}
	closed := make(chan error, 1)
	go func() { closed <- pool.Close() }()
	select {
	case <-closed:
		t.Error("the pool closed while a connection of it was in use")
	case <-time.After(50 * time.Millisecond):
	}
	lease.Release()
	if err := <-closed; err != nil {
		t.Error(err)
	}
	if n := p.servers["b"].openAfter(time.Second); n != 0 {
		t.Errorf("%d connections to b are open", n)
	}
}

// overTLS makes a server answer over TLS, with a certificate for one name that authority signed, and returns the
// certificate's fingerprint.
func (s *scriptedServer) overTLS(host string, authority *x509.Certificate, key *ecdsa.PrivateKey, seen func(name string)) [32]byte {
	own, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		s.p.Fatal(err)
	}
	template := &x509.Certificate{
		SerialNumber: big.NewInt(2), Subject: pkix.Name{CommonName: "mnemic-server"},
		NotBefore: time.Now().Add(-time.Hour), NotAfter: time.Now().Add(time.Hour), ExtKeyUsage: []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
	}
	if ip := net.ParseIP(host); ip != nil {
		template.IPAddresses = []net.IP{ip}
	} else {
		template.DNSNames = []string{host}
	}
	der, err := x509.CreateCertificate(rand.Reader, template, authority, own.Public(), key)
	if err != nil {
		s.p.Fatal(err)
	}
	certificate, err := x509.ParseCertificate(der)
	if err != nil {
		s.p.Fatal(err)
	}
	s.ln = tls.NewListener(s.ln, &tls.Config{GetCertificate: func(hello *tls.ClientHelloInfo) (*tls.Certificate, error) {
		seen(hello.ServerName)
		return &tls.Certificate{Certificate: [][]byte{der}, PrivateKey: own}, nil
	}})
	return sha256.Sum256(certificate.RawSubjectPublicKeyInfo)
}

func newAuthority(t *testing.T) (*x509.Certificate, *ecdsa.PrivateKey) {
	t.Helper()
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	der, err := x509.CreateCertificate(rand.Reader, &x509.Certificate{
		SerialNumber: big.NewInt(1), Subject: pkix.Name{CommonName: "authority"}, IsCA: true, BasicConstraintsValid: true,
		NotBefore: time.Now().Add(-time.Hour), NotAfter: time.Now().Add(time.Hour), KeyUsage: x509.KeyUsageCertSign,
	}, &x509.Certificate{Subject: pkix.Name{CommonName: "authority"}}, key.Public(), key)
	if err != nil {
		t.Fatal(err)
	}
	authority, err := x509.ParseCertificate(der)
	if err != nil {
		t.Fatal(err)
	}
	return authority, key
}

func (s *scriptedServer) signedIn() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.signIns
}

func TestTheFingerprintsOfAGroupsList(t *testing.T) {
	// One fingerprint is enough for a group: the list names those of the others, and one it names wrongly gets no password.
	authority, key := newAuthority(t)
	var ofA [32]byte
	p := scripted(t, "{a}/shop", `"a": {`+takesWrites+`}, "b": {`+onlyReads+`}, "c": {`+onlyReads+`}`)
	p.prepare = func(s *scriptedServer) {
		own := s.overTLS("elsewhere.test", authority, key, func(string) {})
		switch s.name {
		case "a":
			ofA = own
		case "b":
			s.fingerprint = &own
		case "c":
			s.fingerprint = &ofA
			if own == ofA {
				t.Fatal("two servers have one key")
			}
		}
	}
	pool := p.follow(func(cfg *PoolConfig) { cfg.TLS, cfg.CertificateFingerprint = true, hex.EncodeToString(ofA[:]) })
	rows, err := pool.Query(context.Background(), "ROWS", RequestOptions{Reads: ReadsReadOnly})
	if err != nil {
		t.Fatal(err)
	}
	_ = rows.Close()
	if n := p.servers["b"].signedIn(); n < 2 {
		t.Errorf("b saw %d sign-ins, want its watch's and a session's", n)
	}
	soon(t, "the refusal of c's certificate", func() bool {
		return slices.ContainsFunc(pool.Servers(), func(s Server) bool {
			return s.ID == "c" && s.State == ServerRefused && s.LastFailure == "its certificate is not trusted"
		})
	})
	if n := p.servers["c"].signedIn(); n != 0 {
		t.Errorf("c, whose certificate is not the one the list names, was sent the password %d times", n)
	}
}

func TestAnAuthorityVouchesForEachServerByItsOwnName(t *testing.T) {
	authority, key := newAuthority(t)
	trusted := x509.NewCertPool()
	trusted.AddCert(authority)
	names := make(chan string, 64)
	p := scripted(t, "{a}/shop", `"a": {`+takesWrites+`}, "b": {`+onlyReads+`}`)
	p.prepare = func(s *scriptedServer) {
		if s.name == "a" {
			s.overTLS("127.0.0.1", authority, key, func(string) {})
			return
		}
		// The list calls b localhost, and names a fingerprint that an authority's word goes before.
		s.address.Host, s.fingerprint = "localhost", &[32]byte{1}
		s.overTLS("localhost", authority, key, func(name string) { names <- name })
	}
	pool := p.follow(func(cfg *PoolConfig) { cfg.TLS, cfg.TLSConfig = true, &tls.Config{RootCAs: trusted} })
	rows, err := pool.Query(context.Background(), "ROWS", RequestOptions{Reads: ReadsReadOnly})
	if err != nil {
		t.Fatal(err)
	}
	_ = rows.Close()
	if name := <-names; name != "localhost" {
		t.Errorf("b was called %q", name)
	}
}

// spans are the operations a telemetry was told of, as "name outcome".
type spans struct {
	mu  sync.Mutex
	all []string
	// port is the port of the server the last operation went to.
	port int
}

func (s *spans) StartOperation(_ context.Context, operation Operation) func(error) {
	return func(err error) {
		kind := ""
		if err != nil {
			kind, _ = ErrorType(err)
		}
		s.mu.Lock()
		defer s.mu.Unlock()
		s.all = append(s.all, strings.TrimSpace(operation.Name+" "+kind))
		s.port = operation.Port
	}
}

func (s *spans) Pool(PoolInfo, func() PoolStats) PoolTelemetry { return nil }

// taken are the operations told of since the last call, and the port of the last one.
func (s *spans) taken() (all []string, port int) {
	s.mu.Lock()
	defer s.mu.Unlock()
	all, s.all = s.all, nil
	return all, s.port
}

func TestEachSendingIsAnOperation(t *testing.T) {
	seen := &spans{}
	p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {"WORK": [["Transient/BUSY, nothing in doubt"], ["done"]]}}, "b": {`+onlyReads+`}`,
		func(cfg *PoolConfig) { cfg.Telemetry = seen })
	if _, err := pool.Exec(context.Background(), "WORK"); err != nil {
		t.Fatal(err)
	}
	if got, _ := seen.taken(); !slices.Equal(got, []string{"WORK Transient/BUSY", "WORK"}) {
		t.Errorf("the operations are %q", got)
	}
	rows, err := pool.Query(context.Background(), "ROWS", RequestOptions{Reads: ReadsReadOnly})
	if err != nil {
		t.Fatal(err)
	}
	_ = rows.Close()
	// Close waits for no answer, so the operation may end after it.
	port := 0
	soon(t, "the end of the read", func() bool {
		var got []string
		got, port = seen.taken()
		return len(got) != 0
	})
	if port != p.servers["b"].address.Port {
		t.Errorf("the read on b names the port %d", port)
	}
	_, none := following(t, "{a}/shop", `"a": {"tells": {"epoch": 7, "flags": ["reads"]}}`, func(cfg *PoolConfig) { cfg.Telemetry, cfg.SelectTimeout = seen, 50*time.Millisecond })
	if _, err := none.Exec(context.Background(), "WORK"); err == nil {
		t.Fatal("a server that only reads took a write")
	}
	if got, _ := seen.taken(); !slices.Equal(got, []string{"WORK NoServer"}) {
		t.Errorf("the operations are %q", got)
	}
}

func TestWhatTheEndOfAWatchSays(t *testing.T) {
	// A server that says it ends a session is about to stop. A watch that just ends may have met an idle limit on its
	// way, so its server stays as it was until a check says otherwise.
	for name, c := range map[string]struct {
		last []byte
		want ServerState
	}{
		"with SessionEnded":      {kit.SessionEnded("SERVER_STOPPING"), ServerSuspect},
		"with SessionTerminated": {kit.SessionTerminated(), ServerSuspect},
		"without a word":         {nil, ServerUp},
	} {
		t.Run(name, func(t *testing.T) {
			p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`}`, nil)
			if _, err := pool.Exec(context.Background(), "WORK"); err != nil {
				t.Fatal(err)
			}
			a := p.servers["a"]
			var watch *scriptedConn
			soon(t, "the watch", func() bool {
				a.mu.Lock()
				defer a.mu.Unlock()
				for c := range a.conns {
					if c.watch && c.reads {
						watch = c
					}
				}
				return watch != nil && pool.Servers()[0].RoundTrip > 0
			})
			a.mu.Lock()
			a.quiet = true
			before := a.signIns
			a.mu.Unlock()
			if c.last != nil {
				watch.write(c.last)
			}
			_ = watch.nc.Close()
			soon(t, "a check", func() bool { return a.signedIn() > before })
			if got := pool.Servers()[0].State; got != c.want {
				t.Errorf("the server is %v, want %v", got, c.want)
			}
		})
	}
}
