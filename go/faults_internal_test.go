// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"context"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"math/rand/v2"
	"net"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"mnemic.io/go/internal/group"
	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

// What went wrong in a pool among several servers, in this client or in another: a write that runs again, a wait that
// never ends, an address that leads elsewhere, a loss the pool forgets and a statement that takes long to send.

// relay stands in front of the scripted servers as a balancer, a forwarded port or a floating address does: it leads each
// new connection to the address target gives then.
type relay struct {
	ln       net.Listener
	accepted atomic.Int32
	// holds leaves a new connection without an answer, and slow bounds the bytes a second it carries to a server, 0 for
	// no bound.
	holds atomic.Bool
	slow  atomic.Int64
	mu    sync.Mutex
	// target is where the connection numbered n leads, set once the servers listen.
	target func(n int) ServerAddress
	conns  []net.Conn
}

func newRelay(t *testing.T) *relay {
	t.Helper()
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	r := &relay{ln: ln}
	t.Cleanup(func() {
		_ = ln.Close()
		r.mu.Lock()
		defer r.mu.Unlock()
		for _, nc := range r.conns {
			_ = nc.Close()
		}
	})
	go func() {
		for {
			nc, err := ln.Accept()
			if err != nil {
				return
			}
			n := int(r.accepted.Add(1))
			// A slow line holds little itself.
			_ = nc.(*net.TCPConn).SetReadBuffer(64 << 10)
			r.keep(nc)
			if !r.holds.Load() {
				go r.carry(nc, n)
			}
		}
	}()
	return r
}

func (r *relay) keep(nc net.Conn) {
	r.mu.Lock()
	r.conns = append(r.conns, nc)
	r.mu.Unlock()
}

func (r *relay) leadsTo(target func(n int) ServerAddress) {
	r.mu.Lock()
	r.target = target
	r.mu.Unlock()
}

func (r *relay) address() ServerAddress {
	return ServerAddress{"127.0.0.1", r.ln.Addr().(*net.TCPAddr).Port}
}

func (r *relay) carry(client net.Conn, n int) {
	defer client.Close()
	r.mu.Lock()
	target := r.target
	r.mu.Unlock()
	server, err := net.Dial("tcp", target(n).String())
	if err != nil {
		return
	}
	defer server.Close()
	r.keep(server)
	go func() {
		_, _ = io.Copy(client, server)
		_ = client.Close()
	}()
	buf := make([]byte, 16<<10)
	for {
		read, err := client.Read(buf)
		if read > 0 {
			if _, err := server.Write(buf[:read]); err != nil {
				return
			}
			if rate := r.slow.Load(); rate != 0 {
				time.Sleep(time.Duration(int64(read) * int64(time.Second) / rate))
			}
		}
		if err != nil {
			return
		}
	}
}

// through has the client dial the relay where it means the server's address, so that the server's name stays its own.
func (r *relay) through(cfg *PoolConfig, server *scriptedServer) {
	r.leadsTo(func(int) ServerAddress { return server.address })
	cfg.DialContext = func(ctx context.Context, network, address string) (net.Conn, error) {
		if address == server.address.String() {
			address = r.address().String()
		}
		return (&net.Dialer{}).DialContext(ctx, network, address)
	}
}

// A transaction whose function fails for a failure from elsewhere was rolled back before it runs again, and one the
// function committed itself never runs again.
func TestAFailureFromElsewhereWritesNothingTwice(t *testing.T) {
	const outer = `"a": {` + takesWrites + `}`
	for name, c := range map[string]struct {
		elsewhere string
		commits   bool
		runs      int
		outcome   string
		received  []string
	}{
		// The second pool tries for as long as a server may take to change, and so does the first, from the end of its first
		// attempt on. So the second attempt ends when the time is over.
		"a second pool that is busy for good": {`"WORK": ["Transient/BUSY, nothing in doubt"]`, false, 2, "Transient/BUSY",
			slices.Repeat([]string{"BEGIN", "WORK"}, 2)},
		"a second pool that is busy for a while": {`"WORK": [["Transient/BUSY"], ["done"]]`, false, 2, "success",
			[]string{"BEGIN", "WORK", "BEGIN", "WORK", "COMMIT"}},
		"a second pool whose session ended": {`"COMMIT": ["SessionTerminated", "(close)"], "BEGIN": [["began"], ["User/INVALID_STATEMENT, nothing in doubt"]]`, false, 1, "User/INVALID_STATEMENT",
			[]string{"BEGIN", "WORK"}},
		"a second pool whose COMMIT is in doubt": {`"COMMIT": ["(close)"], "SHOW": ["schema of an outcome", "unknown", "end of rows"]`, false, 1, "unknown",
			[]string{"BEGIN", "WORK"}},
		"after a COMMIT of the function's own": {`"WORK": ["Transient/BUSY, nothing in doubt"]`, true, 1, "Transient/BUSY",
			[]string{"BEGIN", "WORK", "COMMIT"}},
	} {
		t.Run(name, func(t *testing.T) {
			p := scripted(t, "{a}/shop", outer).hurried()
			pool := p.follow(nil)
			second := scripted(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {`+c.elsewhere+`}}`).hurried().follow(nil)
			ctx, runs := context.Background(), 0
			err := pool.RunTx(ctx, TxOptions{}, func(tx *Tx) error {
				runs++
				if _, err := tx.Exec(ctx, "WORK"); err != nil {
					return err
				}
				if c.commits {
					if _, err := tx.Exec(ctx, "COMMIT"); err != nil {
						return err
					}
				}
				if strings.Contains(c.elsewhere, "WORK") {
					_, err := second.Exec(ctx, "WORK")
					return err
				}
				return second.RunTx(ctx, TxOptions{}, func(*Tx) error { return nil })
			})
			if got := outcomeOf(err); got != c.outcome || runs != c.runs {
				t.Errorf("RunTx returned %v after %d runs, want %s after %d", err, runs, c.outcome, c.runs)
			}
			if got := p.servers["a"].words(); !slices.Equal(got, c.received) {
				t.Errorf("the server received %v, want %v", got, c.received)
			}
		})
	}
}

// Whatever a call waits for, it ends as soon as the pool closes, and with the error for that.
func TestACallThatWaitsEndsWhenThePoolCloses(t *testing.T) {
	const calls = 100
	for name, c := range map[string]struct {
		servers string
		// held has the pool's only connection leased, and mute leaves each one to open without an answer.
		held, mute bool
	}{
		"for a place":                  {servers: `"a": {` + takesWrites + `}`, held: true},
		"for a place on one server":    {servers: `"a": {}`, held: true},
		"for a server":                 {servers: `"a": {"tells": {"epoch": 7, "flags": ["reads"]}}`},
		"for an opening":               {servers: `"a": {` + takesWrites + `}`, mute: true},
		"for an opening on one server": {servers: `"a": {}`, mute: true},
		"for a server that is busy":    {servers: `"a": {` + takesWrites + `, "refuses": {"session": "Transient/BUSY"}}, "b": {"dead": true}`},
		"for its next attempt":         {servers: `"a": {` + takesWrites + `, "answers": {"WORK": ["Transient/BUSY, nothing in doubt"]}}`},
	} {
		t.Run(name, func(t *testing.T) {
			url := "{a}/shop"
			if strings.Contains(c.servers, "dead") {
				url = "{a},{b}/shop"
			}
			p := scripted(t, url, c.servers)
			p.prepare = func(s *scriptedServer) { s.mute = c.mute }
			cfg := p.start()
			cfg.MaxConnections = 1
			if name == "for its next attempt" {
				cfg.MaxConnections = calls
				p.timers.PauseFirst, p.timers.PauseMost = 20*time.Second, 20*time.Second
			}
			for range 100 {
				pool, err := NewPoolConfig(cfg)
				if err != nil {
					t.Fatal(err)
				}
				var lease *Lease
				if c.held {
					if lease, err = pool.Acquire(context.Background()); err != nil {
						t.Fatal(err)
					}
				}
				var begun, ended sync.WaitGroup
				failures := make([]error, calls)
				for i := range calls {
					begun.Add(1)
					ended.Go(func() {
						begun.Done()
						_, failures[i] = pool.Exec(context.Background(), "WORK")
					})
				}
				begun.Wait()
				time.Sleep(time.Duration(rand.IntN(3000)) * time.Microsecond)
				if name == "for its next attempt" {
					soon(t, "the end of every attempt", func() bool { return pool.Stats().Leased+pool.Stats().Opening == 0 && pool.Stats().Idle > 0 })
				}
				closed := make(chan struct{})
				go func() {
					defer close(closed)
					_ = pool.Close()
				}()
				all := make(chan struct{})
				go func() {
					ended.Wait()
					close(all)
				}()
				select {
				case <-all:
				case <-time.After(5 * time.Second):
					t.Fatal("a call never ended")
				}
				if lease != nil {
					lease.Release()
				}
				select {
				case <-closed:
				case <-time.After(5 * time.Second):
					t.Fatal("Close never returned")
				}
				for _, err := range failures {
					if !errors.Is(err, ErrPoolClosed) {
						t.Fatalf("a call ended with %v", err)
					}
				}
			}
		})
	}
}

// The end of the pool is the last a call is told: what the rules decided just before may be carried out after it.
func TestNothingReplacesTheEndOfThePool(t *testing.T) {
	f := newFleet((&PoolConfig{Config: Config{Host: "a.test", Port: 5150}}).resolved(), nil)
	defer f.close(func() {})
	c := f.newCall(asked{})
	c.give(group.Decision{Action: group.Give, Call: &c.Call, End: group.Closed})
	c.give(group.Decision{Action: group.Give, Call: &c.Call})
	if last, _, err := c.next(context.Background(), 0); err != nil || last.End != group.Closed {
		t.Errorf("the call was told %+v and %v", last, err)
	}
}

// An address may lead to another server for each connection, as a balancer's or a service's does. A connection belongs to
// the server that answered on it, whatever its address leads to now, and no call opens one after another without a wait.
func TestAnAddressThatLeadsElsewhere(t *testing.T) {
	const servers = `"a": {` + takesWrites + `}, "b": {` + onlyReads + `}`
	ctx := context.Background()
	reader := RequestOptions{Reads: ReadsReadOnly}
	work := func(t *testing.T, pool *Pool, n int) {
		t.Helper()
		var calls sync.WaitGroup
		for i := range n {
			calls.Go(func() {
				var err error
				if i%2 == 0 {
					_, err = pool.Exec(ctx, "WORK")
				} else {
					_, err = pool.Exec(ctx, "ROWS", reader)
				}
				if err != nil {
					t.Errorf("call %d failed with %v", i, err)
				}
			})
		}
		calls.Wait()
	}
	servedRight := func(t *testing.T, p *groupPlayer, pool *Pool) {
		t.Helper()
		soon(t, "the return of every place", func() bool {
			stats := pool.Stats()
			return stats.Leased+stats.Opening+stats.Returning+stats.Pending == 0
		})
		if a, b := p.servers["a"].words(), p.servers["b"].words(); slices.Contains(a, "ROWS") || slices.Contains(b, "WORK") {
			t.Errorf("a received %v, b %v", a, b)
		}
	}
	t.Run("from one moment on", func(t *testing.T) {
		leads := atomic.Pointer[string]{}
		leads.Store(new("a"))
		r := newRelay(t)
		p := scripted(t, r.address().String()+"/shop", servers).hurried()
		pool := p.follow(func(*PoolConfig) { r.leadsTo(func(int) ServerAddress { return p.servers[*leads.Load()].address }) })
		work(t, pool, 1)
		soon(t, "both servers", func() bool {
			all := pool.Servers()
			return len(all) == 2 && all[0].State == ServerUp && all[1].State == ServerUp
		})
		leads.Store(new("b"))
		before := r.accepted.Load()
		work(t, pool, 12)
		if n := r.accepted.Load() - before; n > 20 {
			t.Errorf("%d connections were opened there", n)
		}
		servedRight(t, p, pool)
	})
	t.Run("to each in turn", func(t *testing.T) {
		r := newRelay(t)
		p := scripted(t, r.address().String()+"/shop", servers).hurried()
		pool := p.follow(func(cfg *PoolConfig) {
			cfg.MaxConnections = 4
			r.leadsTo(func(n int) ServerAddress { return p.servers[string(rune('a'+n%2))].address })
		})
		for range 10 {
			work(t, pool, 8)
		}
		if n := r.accepted.Load(); n > 60 {
			t.Errorf("%d connections were opened there", n)
		}
		servedRight(t, p, pool)
	})
	t.Run("to each in turn, and each names itself by it", func(t *testing.T) {
		r := newRelay(t)
		p := scripted(t, r.address().String()+"/shop", servers).hurried()
		p.prepare = func(s *scriptedServer) { s.named = new(r.address()) }
		pool := p.follow(func(cfg *PoolConfig) {
			cfg.MaxConnections = 4
			r.leadsTo(func(n int) ServerAddress { return p.servers[string(rune('a'+n%2))].address })
		})
		began := time.Now()
		work(t, pool, 16)
		// Each server is checked at most every 20 ms by the kit's times.
		if n, most := int(r.accepted.Load()), 40+int(3*time.Since(began)/(20*time.Millisecond)); n > most {
			t.Errorf("%d connections were opened in %v", n, time.Since(began))
		}
		servedRight(t, p, pool)
	})
}

// A server may accept a session and end it at once. The calls that wait for one that lives do not storm it.
func TestAServerThatEndsEachSessionIsNotStormed(t *testing.T) {
	p := scripted(t, "{a}/shop", `"a": {`+takesWrites+`}`).hurried()
	p.prepare = func(s *scriptedServer) { s.hangsUp = true }
	pool := p.follow(func(cfg *PoolConfig) { cfg.SelectTimeout = time.Second })
	began := time.Now()
	var calls sync.WaitGroup
	for range 4 {
		calls.Go(func() {
			if _, err := pool.Exec(context.Background(), "WORK"); err == nil {
				t.Error("a statement ran on a session that ended")
			}
		})
	}
	calls.Wait()
	s := p.servers["a"]
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.signIns > 250 {
		t.Errorf("the server was signed in to %d times in %v", s.signIns, time.Since(began))
	}
	t.Logf("%d sign-ins in %v", s.signIns, time.Since(began))
}

// A write whose position nobody knows makes the next declared read a current one, whoever sent the write.
func TestAWriteOfUnknownPositionMakesTheNextReadCurrent(t *testing.T) {
	const answers = `"KNOWN": ["position 7, current", "done"], "LOST": ["(close)"], "SILENT": [], "DOUBT": ["Transient/BUSY, in doubt"],
		"UNKNOWN": ["Cancellation/COMMIT_OUTCOME_UNKNOWN"], "ROWSLOST": ["schema", "row", "(close)"], "ROWSLATE": ["schema", "row", {"waitMs": 200}, "end of rows"]`
	const closes, silent, plain = `, "COMMIT": ["(close)"]`, `, "COMMIT": []`, `, "COMMIT": ["done, no transaction"]`
	ctx, writes := context.Background(), RequestOptions{Reads: ReadsWritable}
	var p *groupPlayer
	// endedAt is a context that ends once the server has the statement, which is what makes its position unknown.
	endedAt := func(ctx context.Context, word string) (context.Context, context.CancelFunc) {
		ctx, cancel := context.WithCancel(ctx)
		go func() {
			for ; ctx.Err() == nil; time.Sleep(time.Millisecond) {
				if slices.Contains(p.servers["a"].words(), word) {
					cancel()
				}
			}
		}()
		return ctx, cancel
	}
	fails := func(_ any, err error) error {
		if err == nil {
			return errors.New("it did not fail")
		}
		return nil
	}
	inTransaction := func(lease *Lease, last ...string) (err error) {
		for _, mql := range append([]string{"BEGIN TRANSACTION", "WORK"}, last...) {
			_, err = lease.Exec(ctx, mql)
		}
		return err
	}
	leased := func(does func(lease *Lease) error) func(*Pool) error {
		return func(pool *Pool) error {
			lease, err := pool.Acquire(ctx)
			if err != nil {
				return err
			}
			defer lease.Release()
			return does(lease)
		}
	}
	const committed = `, "COMMIT": ["position 7, current", "done, no transaction"]`
	for name, c := range map[string]struct {
		more string
		does func(*Pool) error
		// keeps is set where nothing is lost.
		keeps bool
	}{
		"nothing": {plain, func(*Pool) error { return nil }, true},
		"a write that was lost": {plain, func(pool *Pool) error {
			return fails(pool.Exec(ctx, "LOST"))
		}, false},
		"a write without a position": {plain, func(pool *Pool) error { _, err := pool.Exec(ctx, "WORK"); return err }, false},
		"a write that says it is unknown": {plain, func(pool *Pool) error {
			return fails(pool.Exec(ctx, "UNKNOWN"))
		}, false},
		"on a lease, lost": {plain, leased(func(lease *Lease) error { return fails(lease.Exec(ctx, "LOST")) }), false},
		"on a lease, cancelled": {plain, leased(func(lease *Lease) error {
			ctx, cancel := endedAt(ctx, "SILENT")
			defer cancel()
			return fails(lease.Exec(ctx, "SILENT"))
		}), false},
		"on a lease, in doubt":                    {plain, leased(func(lease *Lease) error { return fails(lease.Exec(ctx, "DOUBT")) }), false},
		"on a lease, a COMMIT as text lost":       {closes, leased(func(lease *Lease) error { return fails(nil, inTransaction(lease, "COMMIT")) }), false},
		"on a lease, a COMMIT without a position": {plain, leased(func(lease *Lease) error { return inTransaction(lease, "COMMIT") }), false},
		"on a lease, a transaction rolled back":   {plain, leased(func(lease *Lease) error { return inTransaction(lease, "ROLLBACK") }), true},
		"on a lease, lost behind its own COMMIT":  {committed, leased(func(lease *Lease) error { return fails(nil, inTransaction(lease, "COMMIT", "LOST")) }), false},
		"on a lease, a transaction begun and lost": {closes, leased(func(lease *Lease) error {
			tx, err := lease.Begin(ctx, "")
			return errors.Join(err, fails(nil, tx.Commit(ctx)))
		}), false},
		"on a lease, lost inside a transaction": {plain + `, "INSERT": ["(close)"]`, leased(func(lease *Lease) error { return fails(nil, inTransaction(lease, "INSERT")) }), true},
		"rows of a write that were lost": {plain, func(pool *Pool) error {
			rows, err := pool.Query(ctx, "ROWSLOST", writes)
			if err != nil {
				return err
			}
			for rows.Next() {
			}
			return fails(nil, rows.Err())
		}, false},
		"rows of a write that were closed early": {plain, func(pool *Pool) error {
			rows, err := pool.Query(ctx, "ROWSLATE", writes)
			if err != nil {
				return err
			}
			return rows.Close()
		}, false},
		"rows of a write whose context ended": {plain, func(pool *Pool) error {
			ctx, cancel := context.WithCancel(ctx)
			defer cancel()
			rows, err := pool.Query(ctx, "ROWSLATE", writes)
			if err != nil || !rows.Next() {
				return fmt.Errorf("no row: %w", err)
			}
			cancel()
			// The program reads no more of the rows, so nothing but the pool says when it took note of the end.
			soon(p.T, "the end of the rows", func() bool {
				bounds := pool.f.bounds(&pool.f.newCall(asked{reads: ReadsNearest, staleness: 30 * time.Second}).Call)
				return bounds != nil && bounds.MinPosition != 7
			})
			return nil
		}, false},
		"a function that caught it": {silent, func(pool *Pool) error {
			ctx, cancel := endedAt(ctx, "COMMIT")
			defer cancel()
			return fails(nil, pool.RunTx(context.WithoutCancel(ctx), TxOptions{}, func(tx *Tx) error {
				_ = fails(tx.Exec(ctx, "COMMIT"))
				return errors.New("the function's own")
			}))
		}, false},
		"a function cancelled at its COMMIT": {silent, func(pool *Pool) error {
			ctx, cancel := endedAt(ctx, "COMMIT")
			defer cancel()
			return fails(nil, pool.RunTx(ctx, TxOptions{}, func(*Tx) error { return nil }))
		}, false},
		"a write behind the function's own COMMIT": {committed, func(pool *Pool) error {
			return pool.RunTx(ctx, TxOptions{}, func(tx *Tx) error {
				_, err := tx.Exec(ctx, "COMMIT")
				_, last := tx.Exec(ctx, "WORK")
				return errors.Join(err, last)
			})
		}, false},
		"a batch whose COMMIT was lost": {closes, func(pool *Pool) error {
			return fails(pool.Batch(ctx, []BatchStatement{{MQL: "WORK"}}, BatchOptions{}))
		}, false},
		"a transaction function whose COMMIT was lost": {closes + `, "SHOW": ["schema of an outcome", "unknown", "end of rows"]`, func(pool *Pool) error {
			return fails(nil, pool.RunTx(ctx, TxOptions{}, func(*Tx) error { return nil }))
		}, false},
	} {
		for _, direct := range []string{"", "&direct=true"} {
			t.Run(name+direct, func(t *testing.T) {
				p = scripted(t, "{a}/shop?reads=nearest&staleness=30s"+direct, `"a": {`+takesWrites+`, "answers": {`+answers+c.more+`}}`)
				p.frames["Cancellation/COMMIT_OUTCOME_UNKNOWN"] = hex.EncodeToString(kit.Error(0, 0, protocol.ClassCancellation, commitOutcomeUnknown, "Unknown."))
				pool := p.follow(func(cfg *PoolConfig) { cfg.CancelGrace = 50 * time.Millisecond })
				if _, err := pool.Exec(ctx, "KNOWN"); err != nil {
					t.Fatal(err)
				}
				read := func() any {
					t.Helper()
					rows, err := pool.Query(ctx, "ROWS")
					if err != nil {
						t.Fatal(err)
					}
					for rows.Next() {
					}
					if rows.Err() != nil {
						t.Fatal(rows.Err())
					}
					s := p.servers["a"]
					s.mu.Lock()
					defer s.mu.Unlock()
					if last := len(s.received) - 1; s.received[last] == "ROWS" {
						return s.declared[last]
					}
					return s.received
				}
				if got := fmt.Sprint(read()); got != "map[maxStalenessMs:30000 minPosition:7]" {
					t.Fatalf("the read before went out with %v", got)
				}
				if err := c.does(pool); err != nil {
					t.Fatal(err)
				}
				want := "map[maxStalenessMs:0 minPosition:<nil>]"
				if c.keeps {
					want = "map[maxStalenessMs:30000 minPosition:7]"
				}
				if got := fmt.Sprint(read()); got != want {
					t.Errorf("the read after went out with %v, want %v", got, want)
				}
			})
		}
	}
}

// A statement that takes longer to send than a Pong may take is no silence of the server: its bytes leave all the time.
// What the system holds of it takes less than that time, but more than it when the client does not bound it: 550 KB on
// macOS instead of 830, 420 of them on the side of the relay, and 300 KB on Linux instead of all.
func TestAStatementThatTakesLongToSendLosesNoConnection(t *testing.T) {
	for name, c := range map[string]struct {
		send     func(ctx context.Context, pool *Pool, big []byte) error
		received []string
		// takeover has another server take over the writes as the statement leaves, which then has the short time. The
		// server before it goes on telling of itself, which takes no time from the bytes that still wait.
		takeover bool
	}{
		"a statement": {send: func(ctx context.Context, pool *Pool, big []byte) error {
			_, err := pool.Exec(ctx, "WORK", Named("Big", big))
			return err
		}, received: []string{"WORK", "WORK"}},
		"a statement as another server takes over": {send: func(ctx context.Context, pool *Pool, big []byte) error {
			_, err := pool.Exec(ctx, "WORK", Named("Big", big))
			return err
		}, received: []string{"WORK", "WORK"}, takeover: true},
		"a batch": {send: func(ctx context.Context, pool *Pool, big []byte) error {
			third := BatchStatement{MQL: "WORK", Args: []any{Named("Big", big[:len(big)/3])}}
			_, err := pool.Batch(ctx, []BatchStatement{third, third, third}, BatchOptions{})
			return err
		}, received: []string{"WORK", "BEGIN", "WORK", "WORK", "WORK", "COMMIT"}},
	} {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			r := newRelay(t)
			p := scripted(t, "{a},{b}/shop", `"a": {`+takesWrites+`}, "b": {"tells": {"epoch": 7, "flags": ["reads"], "writable": "a"}}`).hurried()
			p.timers.pong, p.timers.shortPong = 1800*time.Millisecond, 1200*time.Millisecond
			pool := p.follow(func(cfg *PoolConfig) { r.through(cfg, p.servers["a"]) })
			ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
			defer cancel()
			if _, err := pool.Exec(ctx, "WORK"); err != nil {
				t.Fatal(err)
			}
			r.slow.Store(384 << 10)
			began := time.Now()
			if c.takeover {
				soon(t, "the watch of b", func() bool { return pool.Servers()[1].State == ServerUp })
				defer time.AfterFunc(500*time.Millisecond, func() { p.change(map[string]*groupTells{"b": {Epoch: 8, Flags: []string{"writes", "reads"}}}) }).Stop()
				for i := range 4 {
					defer time.AfterFunc(time.Duration(1000+300*i)*time.Millisecond, func() {
						p.change(map[string]*groupTells{"a": {Epoch: 8, Flags: []string{"reads"}, Writable: "b"}})
					}).Stop()
				}
			}
			if err := c.send(ctx, pool, make([]byte, 5<<19)); err != nil {
				t.Errorf("after %v: %v", time.Since(began), err)
			}
			if took := time.Since(began); took < 3*p.timers.pong {
				t.Errorf("it took only %v, which shows nothing", took)
			}
			if got := p.servers["a"].words(); !slices.Equal(got, c.received) {
				t.Errorf("the server received %v, want %v", got, c.received)
			}
		})
	}
}

// A server that takes no byte any more is found out while a statement is being sent.
func TestAServerThatTakesNoByteIsFoundOut(t *testing.T) {
	r := newRelay(t)
	p := scripted(t, "{a}/shop", `"a": {`+takesWrites+`}`).hurried()
	pool := p.follow(func(cfg *PoolConfig) { r.through(cfg, p.servers["a"]) })
	ctx := context.Background()
	if _, err := pool.Exec(ctx, "WORK"); err != nil {
		t.Fatal(err)
	}
	r.slow.Store(1)
	began := time.Now()
	_, err := pool.Exec(ctx, "WORK", Named("Big", make([]byte, 3<<20)))
	if took := time.Since(began); !errors.As(err, new(*TxOutcomeUnknownError)) || !errors.Is(err, ErrTimeout) || took > 3*time.Second {
		t.Errorf("after %v: %v", took, err)
	}
}

// A server that answers nothing any more is found out though the application goes on sending: only what waits in front of
// the Ping shows that the connection lives.
func TestStatementsSentToASilentServerDoNotKeepItAlive(t *testing.T) {
	p := scripted(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {"WORK": ["(deaf)"], "MORE": []}}`).hurried()
	pool := p.follow(nil)
	ctx := context.Background()
	lease, err := pool.Acquire(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer lease.Release()
	failed := make(chan error, 1)
	began := time.Now()
	go func() {
		_, err := lease.Exec(ctx, "WORK")
		failed <- err
	}()
	var more sync.WaitGroup
	defer more.Wait()
	for {
		select {
		case err := <-failed:
			if took := time.Since(began); !errors.As(err, new(*TxOutcomeUnknownError)) || took > 2*time.Second {
				t.Errorf("after %v: %v", took, err)
			}
			return
		case <-time.After(40 * time.Millisecond):
			more.Go(func() { _, _ = lease.Exec(ctx, "MORE") })
		}
	}
}

// A question about a transaction whose answer is lost is asked again, names the transaction it asks about, and says
// nothing of the pool's own writes.
func TestAQuestionWhoseAnswerIsLost(t *testing.T) {
	id := UUID{0x01, 0x93, 0xf2, 0xa1, 0x7b, 0x5c, 0x7d, 0x11, 0x8e, 0x2a, 0x91, 0xb7, 0xc4, 0xd0, 0x5f, 0x13}
	lost := strings.Repeat(`["(close)"], `, 7)
	for name, c := range map[string]struct{ url, answers, outcome string }{
		"several times":      {"{a}/shop", lost + `["schema of an outcome", "committed", "end of rows"]`, "success"},
		"for good":           {"{a}/shop", `["(close)"]`, "unknown"},
		"after its row":      {"{a}/shop", `["schema of an outcome", "committed", "(close)"]`, "unknown"},
		"busy for good":      {"{a}/shop", `["Transient/BUSY, nothing in doubt"]`, "unknown"},
		"on one, direct":     {"{a}/shop?direct=true", `["(close)"]`, "unknown"},
		"and then no server": {"{a}/shop", `["(close)"]`, "unknown"},
		"and then silence":   {"{a}/shop", `["(close)"], []`, "unknown"},
		"and then no one":    {"{a}/shop", lost + `["User/INVALID_STATEMENT, nothing in doubt"]`, "User/INVALID_STATEMENT"},
	} {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			p := scripted(t, c.url, `"a": {`+takesWrites+`, "answers": {"KNOWN": ["position 7, current", "done"], "SHOW": [`+c.answers+`]}}`)
			p.asksAtOnce = true
			if name == "and then no server" {
				// The server is not checked again, so the time to ask ends as the next question waits for one.
				p.timers.CheckGap = 20 * time.Second
			}
			pool := p.follow(func(cfg *PoolConfig) {
				cfg.SettleTimeout = 20 * time.Second
				if c.outcome == "unknown" {
					cfg.SettleTimeout = 1500 * time.Millisecond
				}
			})
			ctx := context.Background()
			if _, err := pool.Exec(ctx, "KNOWN"); err != nil {
				t.Fatal(err)
			}
			_, err := pool.TransactionOutcome(ctx, id, time.Second)
			if got := outcomeOf(err); got != c.outcome {
				t.Errorf("the question ended with %v, want %s", err, c.outcome)
			}
			unknown := new(TxOutcomeUnknownError)
			if errors.As(err, &unknown) && (unknown.TxID != id || name != "busy for good" && !errors.As(err, new(*ConnectionError))) {
				t.Errorf("%v does not name the transaction asked about and the failure", err)
			}
			read := asked{reads: ReadsNearest, staleness: 30 * time.Second}
			if bounds := pool.f.bounds(&pool.f.newCall(read).Call); bounds == nil || bounds.MinPosition != 7 {
				t.Errorf("a read after it goes out with %+v", bounds)
			}
		})
	}
}

// A pool that closes ends at once whatever asks what became of a transaction, in each state it may be in. The outcome
// stays unknown, and the call says so with the transaction's id: that the pool is closed is only why.
func TestAPoolThatClosesWhileACallAsksWhatBecameOfATransaction(t *testing.T) {
	id := UUID{0x01, 0x93, 0xf2, 0xa1, 0x7b, 0x5c, 0x7d, 0x11, 0x8e, 0x2a, 0x91, 0xb7, 0xc4, 0xd0, 0x5f, 0x13}
	asked := func(p *groupPlayer) bool { return slices.Contains(p.servers["a"].words(), "SHOW") }
	lost := func(p *groupPlayer) bool { return slices.Contains(p.servers["a"].words(), "COMMIT") }
	ask := func(ctx context.Context, pool *Pool) error {
		_, err := pool.TransactionOutcome(ctx, id, time.Second)
		return err
	}
	commit := func(ctx context.Context, pool *Pool) error {
		return pool.RunTx(ctx, TxOptions{}, func(*Tx) error { return nil })
	}
	const onlyReadsNow = `"COMMIT": [{"push": {"epoch": 8, "flags": ["reads"]}}, "(close)"]`
	for name, c := range map[string]struct {
		does    func(ctx context.Context, pool *Pool) error
		answers string
		// held has the pool's only connection leased, and until says when the pool closes, nil for a moment later.
		held  bool
		until func(p *groupPlayer) bool
		// group is set where only a pool that follows the group comes into the state.
		group bool
	}{
		"the application's question, without an answer":      {does: ask, answers: `"SHOW": []`, until: asked},
		"the application's question, before the next":        {does: ask, answers: `"SHOW": ["(close)"]`, until: asked, group: true},
		"the application's question, waiting for a place":    {does: ask, answers: `"SHOW": []`, held: true},
		"the application's question, waiting for a server":   {does: ask, answers: `"SHOW": [{"push": {"epoch": 8, "flags": ["reads"]}}, "(close)"]`, until: asked, group: true},
		"a function's lost COMMIT, without an answer":        {does: commit, answers: `"COMMIT": ["(close)"], "SHOW": []`, until: asked, group: true},
		"a function's lost COMMIT, before the next question": {does: commit, answers: `"COMMIT": ["(close)"], "SHOW": ["(close)"]`, until: asked, group: true},
		"a function's lost COMMIT, waiting for a server":     {does: commit, answers: onlyReadsNow, until: lost, group: true},
	} {
		for _, direct := range []string{"", "?direct=true"} {
			if direct != "" && c.group {
				continue
			}
			t.Run(name+direct, func(t *testing.T) {
				t.Parallel()
				p := scripted(t, "{a}/shop"+direct, `"a": {`+takesWrites+`, "answers": {`+c.answers+`}}`)
				p.asksAtOnce = true
				p.timers.PauseFirst, p.timers.PauseMost, p.timers.pong = 20*time.Second, 20*time.Second, 20*time.Second
				pool := p.follow(func(cfg *PoolConfig) {
					cfg.MaxConnections, cfg.SelectTimeout, cfg.SettleTimeout = 1, 20*time.Second, 20*time.Second
				})
				ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
				defer cancel()
				if c.held {
					lease, err := pool.Acquire(ctx)
					if err != nil {
						t.Fatal(err)
					}
					defer lease.Release()
				}
				ended := make(chan error, 1)
				go func() { ended <- c.does(ctx, pool) }()
				if c.until != nil {
					soon(t, "the question or the COMMIT", func() bool { return c.until(p) })
				}
				time.Sleep(50 * time.Millisecond)
				go func() { _ = pool.Close() }()
				select {
				case err := <-ended:
					unknown := new(TxOutcomeUnknownError)
					if !errors.As(err, &unknown) || unknown.TxID != id || !errors.Is(err, ErrPoolClosed) {
						t.Errorf("the call ended with %v", err)
					}
				case <-time.After(time.Second):
					t.Error("the call goes on although the pool closes")
				}
			})
		}
	}
}

// The rows of a write that are cut leave its outcome unknown, however late the application reads them.
func TestTheRowsOfAWriteThatWereCut(t *testing.T) {
	for name, query := range map[string]func(ctx context.Context, pool *Pool) (*Rows, func(), error){
		"on the pool": func(ctx context.Context, pool *Pool) (*Rows, func(), error) {
			rows, err := pool.Query(ctx, "ROWS")
			return rows, func() {}, err
		},
		"on a lease": func(ctx context.Context, pool *Pool) (*Rows, func(), error) {
			lease, err := pool.Acquire(ctx)
			if err != nil {
				return nil, nil, err
			}
			rows, err := lease.Query(ctx, "ROWS")
			return rows, lease.Release, err
		},
	} {
		t.Run(name, func(t *testing.T) {
			_, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {"ROWS": ["schema", "row", "(close)"]}}`, nil)
			rows, release, err := query(context.Background(), pool)
			if err != nil {
				t.Fatal(err)
			}
			<-rows.req.finishedCh
			release()
			soon(t, "the end of the lease", func() bool { stats := pool.Stats(); return stats.Leased+stats.Returning == 0 })
			for rows.Next() {
			}
			unknown := new(TxOutcomeUnknownError)
			if !errors.As(rows.Err(), &unknown) || unknown.TxID == (UUID{}) {
				t.Errorf("the rows ended with %v", rows.Err())
			}
		})
	}
}

// So does a COMMIT whose lease is given back while it is on its way.
func TestALeaseGivenBackUnderItsCommitLeavesTheOutcomeUnknown(t *testing.T) {
	p, pool := following(t, "{a}/shop", `"a": {`+takesWrites+`, "answers": {"COMMIT": []}}`, nil)
	ctx := context.Background()
	lease, err := pool.Acquire(ctx)
	if err != nil {
		t.Fatal(err)
	}
	tx, err := lease.Begin(ctx, IsolationDefault)
	if err != nil {
		t.Fatal(err)
	}
	go func() {
		for !slices.Contains(p.servers["a"].words(), "COMMIT") {
			time.Sleep(time.Millisecond)
		}
		lease.Release()
	}()
	err = tx.Commit(ctx)
	unknown := new(TxOutcomeUnknownError)
	if id, _ := tx.ID(); !errors.As(err, &unknown) || unknown.TxID != id {
		t.Errorf("Commit returned %v", err)
	}
}

// Connections given back go to the calls that wait for their turn to open one.
func TestAConnectionGivenBackGoesToACallThatWaitsToOpenOne(t *testing.T) {
	r := newRelay(t)
	p := scripted(t, "{a}/shop", `"a": {`+takesWrites+`}`)
	pool := p.follow(func(cfg *PoolConfig) { r.through(cfg, p.servers["a"]) })
	ctx := context.Background()
	var leases []*Lease
	for range 3 {
		lease, err := pool.Acquire(ctx)
		if err != nil {
			t.Fatal(err)
		}
		leases = append(leases, lease)
	}
	r.holds.Store(true)
	var calls sync.WaitGroup
	var served atomic.Int32
	for range 5 {
		calls.Go(func() {
			if _, err := pool.Exec(ctx, "WORK"); err == nil {
				served.Add(1)
			}
		})
	}
	soon(t, "the calls that wait", func() bool { stats := pool.Stats(); return stats.Opening == 2 && stats.Pending == 3 })
	for _, lease := range leases {
		lease.Release()
	}
	began := time.Now()
	soon(t, "the end of the three", func() bool { return served.Load() == 3 })
	if took := time.Since(began); took > time.Second {
		t.Errorf("the three waited %v", took)
	}
	_ = pool.Close()
	calls.Wait()
}

// Contexts end at any moment of a call, while servers take over from each other and close connections, and the pool closes
// in the middle or at the end: every call ends, every place comes back, and no write takes effect twice.
func TestContextsThatEndAtAnyMoment(t *testing.T) {
	const answers = `"WORK": [["done"], ["done"], [{"waitMs": 2}, "done"], ["Transient/BUSY, nothing in doubt"], ["done"], ["(close)"]]`
	for round := range 8 {
		closes := round%2 == 1
		t.Run(fmt.Sprint(round), func(t *testing.T) {
			p := scripted(t, "{a},{b}/shop", `"a": {`+takesWrites+`, "answers": {`+answers+`}}, "b": {`+onlyReads+`, "answers": {`+answers+`}}`).hurried()
			pool := p.follow(func(cfg *PoolConfig) {
				cfg.MaxConnections, cfg.AcquireTimeout, cfg.CancelGrace = 3, 200*time.Millisecond, 20*time.Millisecond
			})
			stop := make(chan struct{})
			var changes, calls sync.WaitGroup
			changes.Go(func() {
				for epoch := int64(8); ; epoch++ {
					select {
					case <-stop:
						return
					case <-time.After(15 * time.Millisecond):
					}
					writer, reader := "a", "b"
					if epoch%2 == 0 {
						writer, reader = "b", "a"
					}
					p.change(map[string]*groupTells{writer: {Epoch: epoch, Flags: []string{"writes", "reads", "staleReads", "outcomes"}}})
					p.change(map[string]*groupTells{reader: {Epoch: epoch, Flags: []string{"reads", "staleReads"}, Writable: writer}})
				}
			})
			var mu sync.Mutex
			var saved []string
			for caller := range 12 {
				calls.Go(func() {
					for i := range 30 {
						ctx, cancel := context.WithTimeout(context.Background(), time.Duration(rand.IntN(12000))*time.Microsecond)
						work := fmt.Sprintf("WORK %d %d", caller, i)
						err := errors.New("nothing was to be saved")
						switch i % 5 {
						case 0, 1:
							_, err = pool.Exec(ctx, work)
						case 2:
							if rows, err := pool.Query(ctx, "ROWS", RequestOptions{Reads: ReadsNearest}); err == nil {
								_ = rows.Next()
								_ = rows.Close()
							}
						case 3:
							err = pool.RunTx(ctx, TxOptions{}, func(tx *Tx) error { _, err := tx.Exec(ctx, work); return err })
						case 4:
							var lease *Lease
							if lease, err = pool.Acquire(ctx); err == nil {
								_, err = lease.Exec(ctx, work)
								lease.Release()
							}
						}
						cancel()
						if err == nil {
							mu.Lock()
							saved = append(saved, work)
							mu.Unlock()
						}
					}
				})
			}
			if closes {
				time.Sleep(time.Duration(rand.IntN(60)) * time.Millisecond)
				if err := pool.Close(); err != nil {
					t.Error(err)
				}
			}
			ended := make(chan struct{})
			go func() {
				calls.Wait()
				close(ended)
			}()
			select {
			case <-ended:
			case <-time.After(20 * time.Second):
				t.Fatal("a call never ended")
			}
			close(stop)
			changes.Wait()
			soon(t, "the return of every place", func() bool {
				stats := pool.Stats()
				return stats.Leased+stats.Opening+stats.Returning+stats.Pending == 0
			})
			if err := pool.Close(); err != nil {
				t.Error(err)
			}
			for name, s := range p.servers {
				if n := s.openAfter(time.Second); n != 0 {
					t.Errorf("%d connections to %s are open", n, name)
				}
			}
			p.mu.Lock()
			defer p.mu.Unlock()
			for work, times := range p.written {
				if times != 1 {
					t.Errorf("%s took effect %d times", work, times)
				}
			}
			for _, work := range saved {
				if p.written[work] != 1 {
					t.Errorf("%s succeeded and took effect %d times", work, p.written[work])
				}
			}
			if !closes && len(saved) == 0 {
				t.Error("nothing was saved, which shows nothing")
			}
		})
	}
}

// What a batch saved before it failed, by a COMMIT or a ROLLBACK of its own or beside its transaction, is not missed by the
// next read, whoever ran it. One whose statements all go with their transaction leaves that read as it was.
func TestWhatAFailedBatchSavedByItselfIsNotMissed(t *testing.T) {
	const refused, doubt, closes = `["User/INVALID_STATEMENT, nothing in doubt"]`, `["Transient/BUSY, in doubt"]`, `["(close)"]`
	const committed, untold = `["position 9, current", "done, no transaction"]`, `["done, no transaction"]`
	const current, nine, before = "map[maxStalenessMs:0 minPosition:<nil>]", "map[maxStalenessMs:60000 minPosition:9]", "map[maxStalenessMs:60000 minPosition:7]"
	ways := map[string]func(context.Context, *Pool, []BatchStatement) error{
		"a pool": func(ctx context.Context, pool *Pool, batch []BatchStatement) error {
			_, err := pool.Batch(ctx, batch, BatchOptions{})
			return err
		},
		"a lease": func(ctx context.Context, pool *Pool, batch []BatchStatement) error {
			lease, err := pool.Acquire(context.Background())
			if err != nil {
				return nil
			}
			defer lease.Release()
			_, err = lease.Batch(ctx, batch, BatchOptions{})
			return err
		},
		// A function has no batch, so it sends the statements one by one, and sees to their failures itself.
		"a function": func(ctx context.Context, pool *Pool, batch []BatchStatement) error {
			return pool.RunTx(context.Background(), TxOptions{Retry: RetryPolicy{MaxAttempts: 1}}, func(tx *Tx) error {
				for _, st := range batch {
					_, _ = tx.Exec(ctx, st.MQL)
				}
				return errors.New("the function's own")
			})
		},
	}
	for name, c := range map[string]struct {
		batch   string
		answers string
		// want is what the next read asks for.
		want string
		// cancels is the statement at whose arrival the caller gives up, if any.
		cancels string
	}{
		"refused behind its COMMIT":                   {"INSERT|COMMIT|UPDATE", `"COMMIT": ` + committed + `, "UPDATE": ` + refused, nine, ""},
		"refused for a moment behind its COMMIT":      {"INSERT|COMMIT|UPDATE", `"COMMIT": ` + committed + `, "UPDATE": ["Transient/BUSY, nothing in doubt"]`, nine, ""},
		"refused behind a COMMIT without a position":  {"INSERT|COMMIT|UPDATE", `"COMMIT": ` + untold + `, "UPDATE": ` + refused, current, ""},
		"refused behind what its ROLLBACK let out":    {"ROLLBACK|INSERT|UPDATE", `"INSERT": ` + committed + `, "UPDATE": ` + refused, nine, ""},
		"its COMMIT in doubt":                         {"INSERT|COMMIT", `"COMMIT": ` + doubt, current, ""},
		"in doubt behind its COMMIT":                  {"INSERT|COMMIT|UPDATE", `"COMMIT": ` + committed + `, "UPDATE": ` + doubt, current, ""},
		"in doubt behind its ROLLBACK and a refusal":  {"ROLLBACK|INSERT|UPDATE", `"INSERT": ` + refused + `, "UPDATE": ` + doubt, current, ""},
		"in doubt behind its ROLLBACK":                {"ROLLBACK|UPDATE", `"UPDATE": ` + doubt, current, ""},
		"lost behind its ROLLBACK":                    {"ROLLBACK|UPDATE", `"UPDATE": ` + closes, current, ""},
		"its COMMIT lost":                             {"INSERT|COMMIT", `"COMMIT": ` + closes, current, ""},
		"lost behind its COMMIT":                      {"INSERT|COMMIT|UPDATE", `"COMMIT": ` + committed + `, "UPDATE": ` + closes, current, ""},
		"lost behind its ROLLBACK and a refusal":      {"ROLLBACK|INSERT|UPDATE", `"INSERT": ` + refused + `, "UPDATE": ` + closes, current, ""},
		"cancelled at its COMMIT":                     {"INSERT|COMMIT", `"COMMIT": []`, current, "COMMIT"},
		"cancelled behind its COMMIT":                 {"INSERT|COMMIT|UPDATE", `"COMMIT": ` + committed + `, "UPDATE": []`, current, "UPDATE"},
		"lost at what commits beside its transaction": {"INSERT|GRANT", `"GRANT": ` + closes, current, ""},
		"in doubt at what commits beside it":          {"INSERT|GRANT", `"GRANT": ` + doubt, current, ""},
		"cancelled at what commits beside it":         {"INSERT|GRANT", `"GRANT": []`, current, "GRANT"},
		"refused at what commits beside it":           {"INSERT|GRANT", `"GRANT": ` + refused, before, ""},
		"refused, and nothing saved":                  {"INSERT|UPDATE", `"UPDATE": ` + refused, before, ""},
		"cancelled, and nothing saved":                {"INSERT|UPDATE", `"UPDATE": []`, before, "UPDATE"},
		"lost, and nothing saved":                     {"INSERT|UPDATE", `"UPDATE": ` + closes, before, ""},
	} {
		for way, run := range ways {
			if name == "lost, and nothing saved" && way == "a pool" {
				// It sends such a batch again (TestABatchAmongSeveralServers).
				continue
			}
			want := c.want
			if strings.HasSuffix(name, "and a refusal") && way != "a function" {
				// A batch stops at the refusal and writes nothing behind it, and a function goes on.
				want = before
			}
			t.Run(name+" on "+way, func(t *testing.T) {
				p, pool := following(t, "{a},{b}/shop", `"a": {`+takesWrites+`, "answers": {"KNOWN": ["position 7, current", "done"], `+c.answers+`}}, "b": {`+onlyReads+`}`,
					func(cfg *PoolConfig) { cfg.CancelGrace = 50 * time.Millisecond })
				if _, err := pool.Exec(context.Background(), "KNOWN"); err != nil {
					t.Fatal(err)
				}
				ctx, cancel := context.WithCancel(context.Background())
				defer cancel()
				if c.cancels != "" {
					go func() {
						for ; ctx.Err() == nil; time.Sleep(time.Millisecond) {
							if slices.Contains(p.servers["a"].words(), c.cancels) {
								cancel()
							}
						}
					}()
				}
				var batch []BatchStatement
				for mql := range strings.SplitSeq(c.batch, "|") {
					batch = append(batch, BatchStatement{MQL: mql})
				}
				if err := run(ctx, pool, batch); err == nil {
					t.Fatal("it did not fail")
				}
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
				if got := fmt.Sprint(b.declared[len(b.declared)-1]); got != want {
					t.Errorf("the next read went out with %v, want %v", got, want)
				}
			})
		}
	}
}
