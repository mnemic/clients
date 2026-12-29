// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"net"
	"os"
	"os/exec"
	"reflect"
	"regexp"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

// TestGroupScenarios plays the kit's scenarios of several servers (conformance.md#groupsjson): scripted servers on
// loopback, a pool that follows them, and what the application got and every server received. A pool of this client gives
// no function a connection without a transaction, so it passes over the scenarios of one.
func TestGroupScenarios(t *testing.T) {
	file := readGroups(t)
	for _, s := range file.Scenarios {
		t.Run(s.Name, func(t *testing.T) {
			t.Parallel()
			switch {
			case s.has(func(step *groupStep) bool { return step.Function != nil }):
				t.Skip("the pool has no function on a connection without a transaction")
			case s.standsStill() && !alone():
				playAlone(t)
			default:
				file.player(t, s).play()
			}
		})
	}
}

// playsAlone is set in the environment of a process that plays one scenario and nothing beside it.
const playsAlone = "MNEMIC_TEST_PLAYS_ALONE"

func alone() bool { return os.Getenv(playsAlone) != "" }

// playAlone plays the scenario of t in a process of its own, which stands still without holding the others.
func playAlone(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("nothing holds a process here")
	}
	self, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	test, name, _ := strings.Cut(t.Name(), "/")
	cmd := exec.Command(self, "-test.v", "-test.run=^"+test+"$/^"+regexp.QuoteMeta(name)+"$")
	cmd.Env = append(os.Environ(), playsAlone+"=1")
	if out, err := cmd.CombinedOutput(); err != nil || !strings.Contains(string(out), "--- PASS: "+t.Name()) {
		t.Errorf("%v\n%s", err, out)
	}
}

type groupsFile struct {
	Times     map[string]int      `json:"times"`
	Answers   map[string][]any    `json:"answers"`
	Frames    map[string]string   `json:"frames"`
	Scenarios []*scenarioOfGroups `json:"scenarios"`
}

// readGroups reads the scenarios, and fails for a word it does not know, which would leave something out unseen.
func readGroups(t *testing.T) *groupsFile {
	t.Helper()
	var text json.RawMessage
	kit.Read(t, "groups.json", &text)
	decoder := json.NewDecoder(bytes.NewReader(text))
	decoder.UseNumber()
	decoder.DisallowUnknownFields()
	var file groupsFile
	if err := decoder.Decode(&file); err != nil {
		t.Fatal(err)
	}
	return &file
}

func (file *groupsFile) player(t *testing.T, s *scenarioOfGroups) *groupPlayer {
	p := &groupPlayer{T: t, scenario: s, answers: file.Answers, frames: file.Frames, servers: map[string]*scriptedServer{}, relays: map[string]*relay{}, arrivals: map[string]int{}, written: map[string]int{}}
	times := maps.Clone(file.Times)
	maps.Copy(times, s.Times)
	p.times(times)
	return p
}

type scenarioOfGroups struct {
	Name    string                  `json:"name"`
	About   string                  `json:"about"`
	Section string                  `json:"section"`
	URL     string                  `json:"url"`
	Own     *bool                   `json:"ownWrites"`
	Across  []string                `json:"countsAnswersAcross"`
	Times   map[string]int          `json:"times"`
	Servers map[string]*groupServer `json:"servers"`
	Run     []*groupStep            `json:"run"`
	Then    struct {
		Received map[string][]string `json:"received"`
		AtMost   map[string]int      `json:"atMost"`
		Declared map[string][]any    `json:"declared"`
	} `json:"then"`
}

func (s *scenarioOfGroups) has(what func(*groupStep) bool) bool {
	return slices.ContainsFunc(s.Run, what)
}

type groupServer struct {
	Tells       *groupTells         `json:"tells"`
	Answers     map[string][]any    `json:"answers"`
	Dead        bool                `json:"dead"`
	Silent      bool                `json:"silent"`
	Refuses     map[string]refusals `json:"refuses"`
	LeastAgeMs  int                 `json:"leastAgeMs"`
	NeedsNoWait bool                `json:"needsNoWait"`
	// ReadsPerSecond bounds the bytes read from each connection, 0 for no bound.
	ReadsPerSecond int `json:"readsBytesPerSecond"`
	// LeadsTo makes it an address alone, which leads to the server named.
	LeadsTo string `json:"leadsTo"`
}

// refusals are the frames that answer one Connect after another, the last of them each later one too; an empty one stands
// for Connect-Ok.
type refusals []string

func (r *refusals) UnmarshalJSON(text []byte) error {
	var one string
	if json.Unmarshal(text, &one) == nil {
		*r = refusals{one}
		return nil
	}
	return json.Unmarshal(text, (*[]string)(r))
}

type groupTells struct {
	Group       *int      `json:"group"`
	Revision    *int      `json:"revision"`
	Epoch       int64     `json:"epoch"`
	Flags       []string  `json:"flags"`
	StalenessMs *uint32   `json:"stalenessMs"`
	Reason      string    `json:"reason"`
	Servers     *[]string `json:"servers"`
	Writable    string    `json:"writable"`
}

type groupStep struct {
	Execute            string                 `json:"execute"`
	ParameterBytes     int                    `json:"parameterBytes"`
	Query              string                 `json:"query"`
	Transaction        []string               `json:"transaction"`
	Function           []any                  `json:"function"`
	Lease              []string               `json:"lease"`
	Batch              []string               `json:"batch"`
	TransactionOutcome *struct{ AgeMs int }   `json:"transactionOutcome"`
	Change             map[string]*groupTells `json:"change"`
	Leads              map[string]string      `json:"leads"`
	Together           []*groupStep           `json:"together"`
	Read               *struct {
		Reads       string `json:"reads"`
		StalenessMs int    `json:"stalenessMs"`
		After       string `json:"after"`
	} `json:"read"`
	During *struct {
		AfterMs      int                    `json:"afterMs"`
		Change       map[string]*groupTells `json:"change"`
		StandStillMs int                    `json:"standStillMs"`
	} `json:"during"`
	CancelAfterMs  int            `json:"cancelAfterMs"`
	PauseMs        int            `json:"pauseMs"`
	LeaveAfterRows int            `json:"leaveAfterRows"`
	WithinMs       int            `json:"withinMs"`
	AtLeastMs      int            `json:"atLeastMs"`
	Then           map[string]any `json:"then"`
}

type groupPlayer struct {
	*testing.T
	scenario *scenarioOfGroups
	answers  map[string][]any
	frames   map[string]string
	timers   groupTimes
	// short are the times of the kit where timers are an application's.
	short   groupTimes
	servers map[string]*scriptedServer
	// relays are the addresses that lead to a server.
	relays   map[string]*relay
	mu       sync.Mutex
	arrivals map[string]int
	// unknown is the transaction whose outcome a step left unknown last.
	unknown UUID
	// written counts how often each WORK took effect, by its whole text.
	written map[string]int
	// asksAtOnce is set where the application asks about a transaction itself, with no time to wait and any age.
	asksAtOnce bool
	// prepare changes a server before it starts, unless it is nil.
	prepare func(*scriptedServer)
}

// standsStill reports whether the whole process is held in s.
func (s *scenarioOfGroups) standsStill() bool {
	return s.has(func(step *groupStep) bool { return step.During != nil && step.During.StandStillMs != 0 })
}

// ms is a time of the scenario as it is played. One that holds the process is played four times slower, its times all alike:
// the scripted server shares the process, and has 125 ms left to answer in once that goes on, too little on a busy machine.
func (p *groupPlayer) ms(n int) time.Duration {
	pace := time.Duration(1)
	if p.scenario.standsStill() {
		pace = 4
	}
	return time.Duration(n) * time.Millisecond * pace
}

func (p *groupPlayer) times(given map[string]int) {
	of := func(name string) time.Duration {
		ms, there := given[name]
		if !there {
			p.Fatalf("the scenarios give no %s", name)
		}
		return p.ms(ms)
	}
	p.timers = defaultGroupTimes()
	p.timers.Heartbeat, p.timers.pong, p.timers.shortPong = of("heartbeatMs"), of("pongMs"), of("shortPongMs")
	p.timers.check, p.timers.signIn = of("checkMs"), of("signInMs")
	p.timers.CheckGap, p.timers.DownFirst, p.timers.DownMost, p.timers.Refused = of("checkGapMs"), of("downFirstMs"), of("downMostMs"), of("refusedMs")
	p.timers.Select, p.timers.settle = of("selectMs"), of("settleMs")
}

// start starts the servers and returns the configuration of a pool for them.
func (p *groupPlayer) start() *PoolConfig {
	p.Helper()
	url := p.scenario.URL
	for name, about := range p.scenario.Servers {
		if about.LeadsTo != "" {
			p.relays[name] = newRelay(p.T)
			url = strings.ReplaceAll(url, "{"+name+"}", p.relays[name].address().String())
			continue
		}
		s := p.listen(name, about)
		p.servers[name] = s
		if p.prepare != nil {
			p.prepare(s)
		}
		url = strings.ReplaceAll(url, "{"+name+"}", s.address.String())
	}
	for _, s := range p.servers {
		if s.about.Tells != nil {
			s.report = p.report(s.name, s.about.Tells)
		}
		s.serve()
	}
	for name := range p.relays {
		p.leads(name, p.scenario.Servers[name].LeadsTo)
	}
	cfg, err := ParsePoolConfig(url)
	if err != nil {
		p.Fatal(err)
	}
	cfg.times, cfg.IgnoreOwnWrites = &p.timers, p.scenario.Own != nil && !*p.scenario.Own
	return cfg
}

// leads has the address named lead each new connection to another server.
func (p *groupPlayer) leads(name, to string) {
	address := p.servers[to].address
	p.relays[name].leadsTo(func(int) ServerAddress { return address })
}

func (p *groupPlayer) play() {
	pool, err := NewPoolConfig(p.start())
	if err != nil {
		p.Fatal(err)
	}
	for i, step := range p.scenario.Run {
		p.step(pool, i+1, step)
	}
	if err := pool.Close(); err != nil {
		p.Error(err)
	}
	received, declared := map[string][]string{}, map[string][]any{}
	for name, s := range p.servers {
		if open := s.openAfter(2 * time.Second); open != 0 {
			p.Errorf("the closed pool left %d connections to %s open", open, name)
		}
		received[name], declared[name] = s.received, s.declared
	}
	for names, want := range p.scenario.Then.Received {
		got := []string{}
		for _, name := range strings.Split(names, " or ") {
			got = append(got, received[name]...)
		}
		if !reflect.DeepEqual(got, want) {
			p.Errorf("%s received %v, want %v", names, got, want)
		}
	}
	for name, most := range p.scenario.Then.AtMost {
		if n := len(received[name]); n > most {
			p.Errorf("%s received %d statements, more than %d", name, n, most)
		}
	}
	for name, want := range p.scenario.Then.Declared {
		if got := declared[name]; !reflect.DeepEqual(got, want) {
			p.Errorf("%s read with %v, want %v", name, got, want)
		}
	}
}

// step does one thing the application does, and compares what it got.
func (p *groupPlayer) step(pool *Pool, number int, step *groupStep) {
	p.change(step.Change)
	for name, to := range step.Leads {
		p.leads(name, to)
	}
	var together sync.WaitGroup
	for _, one := range step.Together {
		together.Go(func() { p.step(pool, number, one) })
	}
	together.Wait()
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	var began atomic.Pointer[time.Time]
	begins := func() { now := time.Now(); began.Store(&now) }
	begins()
	if step.CancelAfterMs != 0 {
		// The caller's time begins once the first server told of itself, which the kit takes for the matter of a moment. A
		// client that is cancelled before it asked any knows of no group, and looks for none until the next call.
		over := make(chan struct{})
		defer close(over)
		go func() {
			for pool.Servers()[0].State == ServerNew {
				select {
				case <-over:
					return
				case <-time.After(time.Millisecond):
				}
			}
			begins()
			select {
			case <-over:
			case <-time.After(p.ms(step.CancelAfterMs)):
				cancel()
			}
		}()
	}
	if during := step.During; during != nil {
		happened := make(chan struct{})
		timer := time.AfterFunc(p.ms(during.AfterMs), func() {
			defer close(happened)
			p.change(during.Change)
			if during.StandStillMs != 0 {
				p.standStill(p.ms(during.StandStillMs))
			}
		})
		defer func() {
			if !timer.Stop() {
				<-happened
			}
		}()
	}
	got := map[string]any{}
	if step.CancelAfterMs == 0 {
		begins()
	}
	switch {
	case step.Execute != "":
		var args []any
		if step.ParameterBytes != 0 {
			args = append(args, Named("Big", make([]byte, step.ParameterBytes)))
		}
		_, err := pool.Exec(ctx, step.Execute, args...)
		got["outcome"] = p.outcome(err)
	case step.Lease != nil:
		got["outcome"] = p.outcome(onLease(ctx, pool, step.Lease))
	case step.Batch != nil:
		batch := make([]BatchStatement, len(step.Batch))
		for i, mql := range step.Batch {
			batch[i].MQL = mql
		}
		_, err := pool.Batch(ctx, batch, BatchOptions{})
		if got["outcome"] = p.outcome(err); err != nil && step.Then["outcome"] == "failed" {
			got["outcome"] = "failed"
		}
	case step.TransactionOutcome != nil:
		p.mu.Lock()
		id := p.unknown
		p.mu.Unlock()
		answer, err := pool.TransactionOutcome(ctx, id, time.Duration(step.TransactionOutcome.AgeMs)*time.Millisecond)
		got["outcome"], got["answer"] = p.outcome(err), string(answer.Outcome)
	case step.Query != "":
		var args []any
		if r := step.Read; r != nil {
			args = append(args, RequestOptions{Reads: Reads(r.Reads), Staleness: time.Duration(r.StalenessMs) * time.Millisecond, After: r.After})
		}
		n := 0
		rows, err := pool.Query(ctx, step.Query, args...)
		if err == nil {
			for rows.Next() {
				if n == 0 {
					time.Sleep(p.ms(step.PauseMs))
				}
				if n++; n == step.LeaveAfterRows {
					break
				}
			}
			if err = rows.Err(); err == nil {
				err = rows.Close()
			}
		}
		got["outcome"], got["rows"] = p.outcome(err), numeral(n)
	case step.Transaction != nil:
		runs := 0
		err := pool.RunTx(ctx, TxOptions{}, func(tx *Tx) error {
			runs++
			for _, mql := range step.Transaction {
				if _, err := tx.Exec(ctx, mql); err != nil {
					return err
				}
			}
			return nil
		})
		got["outcome"], got["runs"] = p.outcome(err), numeral(runs)
	}
	switch took := time.Since(*began.Load()); {
	case step.WithinMs != 0 && took > p.ms(step.WithinMs):
		p.Errorf("step %d took %v, more than %v", number, took, p.ms(step.WithinMs))
	case took < p.ms(step.AtLeastMs):
		p.Errorf("step %d took %v, less than %v", number, took, p.ms(step.AtLeastMs))
	}
	got["position"] = pool.Position()
	for member, want := range step.Then {
		if member == "writable" {
			p.writable(pool, number, want)
			continue
		}
		if !reflect.DeepEqual(got[member], want) {
			p.Errorf("step %d: %s is %v, want %v; the servers are %v", number, member, got[member], want, pool.Servers())
		}
	}
}

// onLease executes statements on a connection taken from the pool, up to the first that fails.
func onLease(ctx context.Context, pool *Pool, statements []string) error {
	lease, err := pool.Acquire(ctx)
	if err != nil {
		return err
	}
	defer lease.Release()
	for _, mql := range statements {
		if _, err := lease.Exec(ctx, mql); err != nil {
			return err
		}
	}
	return nil
}

// standStill holds this whole process for so long: a shell stops it and has it go on.
func (p *groupPlayer) standStill(held time.Duration) {
	pid := os.Getpid()
	if out, err := exec.Command("sh", "-c", fmt.Sprintf("kill -STOP %d; sleep %.3f; kill -CONT %d", pid, held.Seconds(), pid)).CombinedOutput(); err != nil {
		p.Errorf("the process was not held: %v\n%s", err, out)
	}
}

// outcome is what a call gave, and keeps the transaction whose outcome it left unknown.
func (p *groupPlayer) outcome(err error) string {
	var unknown *TxOutcomeUnknownError
	if errors.As(err, &unknown) {
		p.mu.Lock()
		p.unknown = unknown.TxID
		p.mu.Unlock()
	}
	return outcomeOf(err)
}

func (p *groupPlayer) writable(pool *Pool, number int, want any) {
	var got any
	for end := time.Now().Add(10 * time.Second); time.Now().Before(end); time.Sleep(2 * time.Millisecond) {
		got = nil
		for _, s := range pool.Servers() {
			if s.TakesWrites {
				got = s.ID
			}
		}
		if got == want {
			return
		}
	}
	p.Errorf("step %d: %v takes writes, want %v", number, got, want)
}

func outcomeOf(err error) string {
	var (
		none       *NoServerError
		unknown    *TxOutcomeUnknownError
		canceled   *CanceledError
		connection *ConnectionError
		server     *Error
	)
	kind, _ := ErrorType(err)
	switch {
	case err == nil:
		return "success"
	case errors.As(err, &none):
		return none.Code
	case errors.As(err, &unknown):
		return "unknown"
	case errors.As(err, &canceled):
		return "cancelled"
	case kind == "Refused":
		return "refused"
	case errors.As(err, &server):
		return server.Class.String() + "/" + server.Code
	case errors.As(err, &connection):
		return "connection"
	}
	return err.Error()
}

func (p *groupPlayer) change(reports map[string]*groupTells) {
	for name, tells := range reports {
		p.servers[name].push(p.report(name, tells))
	}
}

// report is a report of a server in the members of group-rules.json.
func (p *groupPlayer) report(name string, tells *groupTells) *protocol.GroupReport {
	or := func(n *int) byte {
		if n == nil {
			return 1
		}
		return byte(*n)
	}
	r := &protocol.GroupReport{
		GroupID:  protocol.UUID{6: 0x40, 8: 0x80, 15: or(tells.Group)},
		Instance: [8]byte{name[0], 1}, Epoch: tells.Epoch, Revision: [16]byte{15: or(tells.Revision)}, Reason: tells.Reason, Self: -1, Writable: -1,
	}
	if tells.StalenessMs != nil {
		r.StalenessMs = *tells.StalenessMs
	}
	writable := tells.Writable
	for _, flag := range tells.Flags {
		switch flag {
		case "writes":
			r.Flags |= protocol.GroupTakesWrites
			writable = name
		case "reads":
			r.Flags |= protocol.GroupServesCurrentReads
		case "staleReads":
			r.Flags |= protocol.GroupServesStaleReads
		case "outcomes":
			r.Flags |= protocol.GroupAnswersOutcomes
		}
	}
	listed := []string{"a", "b", "c"}
	if tells.Servers != nil {
		listed = *tells.Servers
	}
	for _, id := range listed {
		s := p.servers[id]
		if s == nil {
			continue
		}
		switch id {
		case name:
			r.Self = len(r.Servers)
		}
		if id == writable {
			r.Writable = len(r.Servers)
		}
		at := s.address
		if s.named != nil && id == name {
			at = *s.named
		}
		listed := protocol.GroupServer{ID: id, Host: at.Host, Port: uint16(at.Port)}
		if s.fingerprint != nil {
			listed.HasFingerprint, listed.Fingerprint = true, *s.fingerprint
		}
		r.Servers = append(r.Servers, listed)
	}
	return r
}

// scriptedServer answers as a scenario says.
type scriptedServer struct {
	p       *groupPlayer
	name    string
	about   *groupServer
	address ServerAddress
	ln      net.Listener
	// fingerprint is the one the reports name for the server, nil for none, and named the address its own
	// report names instead of its own, unless that is nil. hangsUp ends each session as soon as it began, and mute leaves its Connect without an answer.
	fingerprint *[32]byte
	named       *ServerAddress
	hangsUp     bool
	mute        bool
	// silent is set once the server answers nothing any more, on any connection.
	silent atomic.Bool

	mu       sync.Mutex
	report   *protocol.GroupReport
	number   int64
	conns    map[*scriptedConn]struct{}
	received []string
	declared []any
	// question is the last question about a transaction.
	question string
	// refused counts the refusals of each kind of Connect.
	refused map[string]int
	// asked are the features each session asked for, and signIns how many Connects there were, those of watches too.
	asked   []protocol.Features
	signIns int
	// quiet leaves every Connect without an answer.
	quiet bool
}

func (p *groupPlayer) listen(name string, about *groupServer) *scriptedServer {
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		p.Fatal(err)
	}
	address := ln.Addr().(*net.TCPAddr)
	return &scriptedServer{p: p, name: name, about: about, address: ServerAddress{"127.0.0.1", address.Port}, ln: ln, conns: map[*scriptedConn]struct{}{}, refused: map[string]int{}}
}

func (s *scriptedServer) serve() {
	if s.about.Dead {
		_ = s.ln.Close()
		return
	}
	s.p.Cleanup(func() {
		_ = s.ln.Close()
		s.mu.Lock()
		defer s.mu.Unlock()
		for c := range s.conns {
			_ = c.nc.Close()
		}
	})
	go func() {
		for {
			nc, err := s.ln.Accept()
			if err != nil {
				return
			}
			c := &scriptedConn{s: s, nc: nc, statements: make(chan statementRead, 256)}
			s.mu.Lock()
			s.conns[c] = struct{}{}
			s.mu.Unlock()
			go c.read()
			go c.answer()
		}
	}()
}

// push takes a report as the server's own and writes it on every connection that asked for reports.
// followed waits until the client follows s, so that a change that belongs to an answer reaches it as it happens, and
// not once a connection that was still opening tells of it.
func (s *scriptedServer) followed() {
	for end := time.Now().Add(20 * time.Second); ; time.Sleep(time.Millisecond) {
		s.mu.Lock()
		follows := false
		for c := range s.conns {
			follows = follows || c.reads && c.watch
		}
		s.mu.Unlock()
		if follows {
			return
		}
		if time.Now().After(end) {
			s.p.Errorf("the client never followed %s", s.name)
			return
		}
	}
}

func (s *scriptedServer) push(report *protocol.GroupReport) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.number++
	report.Number = s.number
	s.report = report
	for c := range s.conns {
		if c.reads {
			c.write(protocol.AppendFrame(nil, protocol.OpServerGroup, kit.Report(report)))
		}
	}
}

func (s *scriptedServer) openAfter(within time.Duration) int {
	for end := time.Now().Add(within); ; time.Sleep(2 * time.Millisecond) {
		s.mu.Lock()
		n := len(s.conns)
		s.mu.Unlock()
		if n == 0 || time.Now().After(end) {
			return n
		}
	}
}

// statementRead is a statement a session reads with the bounds it was sent with, or a ResetSession, which runs in its order
// among them.
type statementRead struct {
	id     uint32
	mql    string
	bounds any
	reset  bool
}

type scriptedConn struct {
	s          *scriptedServer
	nc         net.Conn
	writeMu    sync.Mutex
	statements chan statementRead
	// reads is set once the Connect asked for reports, deaf once the connection answers no Ping, and watch when the
	// Connect named no database; s.mu guards them.
	reads, deaf, watch bool
	features           protocol.Features
	inside             bool
	// works are the WORKs of the transaction the session holds.
	works []string
}

func (c *scriptedConn) write(frames ...[]byte) {
	c.writeMu.Lock()
	defer c.writeMu.Unlock()
	if c.s.silent.Load() {
		return
	}
	for _, frame := range frames {
		_, _ = c.nc.Write(frame)
	}
}

func (c *scriptedConn) read() {
	defer func() {
		close(c.statements)
		_ = c.nc.Close()
		c.s.mu.Lock()
		delete(c.s.conns, c)
		c.s.mu.Unlock()
	}()
	rate := c.s.about.ReadsPerSecond
	if rate != 0 {
		_ = c.nc.(*net.TCPConn).SetReadBuffer(64 << 10)
	}
	var reader protocol.FrameReader
	buf := make([]byte, 64<<10)
	for {
		n, err := c.nc.Read(buf)
		if err != nil {
			return
		}
		if rate != 0 {
			time.Sleep(time.Duration(n) * time.Second / time.Duration(rate))
		}
		if c.s.about.Silent {
			continue
		}
		reader.Feed(buf[:n])
		for {
			frame, ok, err := reader.Next()
			if err != nil {
				c.s.p.Errorf("%s read a frame it cannot: %v", c.s.name, err)
				return
			}
			if !ok {
				break
			}
			c.take(frame.Opcode, frame.Body)
		}
	}
}

func (c *scriptedConn) take(op protocol.Opcode, body []byte) {
	switch op {
	case protocol.OpPing:
		c.s.mu.Lock()
		deaf := c.deaf
		c.s.mu.Unlock()
		if !deaf {
			c.write(kit.Pong(append([]byte{}, body...)))
		}
	case protocol.OpConnect:
		c.connect(body)
	case protocol.OpResetSession:
		c.statements <- statementRead{id: binary.LittleEndian.Uint32(body), reset: true}
	case protocol.OpExecuteMql:
		c.execute(body)
	}
}

func (c *scriptedConn) connect(body []byte) {
	id, at := binary.LittleEndian.Uint32(body), 6
	var texts [3]string
	for i := range texts {
		n := int(binary.LittleEndian.Uint16(body[at:]))
		texts[i] = string(body[at+2 : at+2+n])
		at += 2 + n
	}
	features := protocol.Features(binary.LittleEndian.Uint32(body[at:]))
	if texts[1] != "app" || texts[2] != "secret" {
		c.s.p.Errorf("%s was asked in by %q", c.s.name, texts[1])
	}
	kind := "session"
	if texts[0] == "" {
		kind = "watch"
	}
	c.s.mu.Lock()
	c.s.signIns++
	c.watch, c.features = kind == "watch", features
	quiet, refusal := c.s.quiet || c.s.mute && kind == "session", ""
	if all := c.s.about.Refuses[kind]; len(all) != 0 && !quiet {
		refusal = all[min(c.s.refused[kind], len(all)-1)]
		c.s.refused[kind]++
	}
	c.s.mu.Unlock()
	if quiet {
		return
	}
	if refusal != "" {
		c.write(c.s.p.frame(refusal, id))
		return
	}
	c.s.mu.Lock()
	defer c.s.mu.Unlock()
	if kind == "session" {
		c.s.asked = append(c.s.asked, features)
	}
	ok := kit.ConnectOk(id, 0, "1.1.0")
	if features&protocol.FeatureServerGroup != 0 && c.s.report != nil {
		c.reads = true
		if c.s.report.Number == 0 {
			c.s.number++
			c.s.report.Number = c.s.number
		}
		ok = protocol.AppendFrame(nil, protocol.OpOk, append(append([]byte{}, ok[5:]...), kit.Report(c.s.report)...))
	}
	c.write(ok)
	if c.s.hangsUp && kind == "session" {
		_ = c.nc.Close()
	}
}

func (c *scriptedConn) execute(body []byte) {
	id, flags, at := binary.LittleEndian.Uint32(body), body[4], 5
	if flags&0x04 != 0 {
		at += 8
	}
	if flags&0x10 != 0 {
		at += 16
	}
	var bounds any
	if flags&0x20 != 0 {
		read := map[string]any{"maxStalenessMs": numeral(binary.LittleEndian.Uint32(body[at:])), "minPosition": nil}
		if least := int64(binary.LittleEndian.Uint64(body[at+4:])); least >= 0 {
			read["minPosition"] = numeral(least)
		}
		bounds = read
		at += 12
	}
	n := int(binary.LittleEndian.Uint32(body[at:]))
	c.statements <- statementRead{id: id, mql: string(body[at+4 : at+4+n]), bounds: bounds}
}

// numeral is a number as the kit is read.
func numeral[N ~int | ~int64 | ~uint32](n N) json.Number {
	return json.Number(strconv.FormatInt(int64(n), 10))
}

func firstWord(mql string) string {
	word, _, _ := strings.Cut(mql, " ")
	return word
}

// frame is a frame of the kit with a request's identifier in it.
func (p *groupPlayer) frame(name string, id uint32) []byte {
	text, there := p.frames[name]
	if !there {
		p.Errorf("the kit has no frame %q", name)
		return nil
	}
	frame := kit.FromHex(p, text)
	if frame[4] >= 0x80 {
		binary.LittleEndian.PutUint32(frame[5:], id)
	}
	return frame
}

// answerTo is what the server sends for a statement, by how often it arrived before.
func (p *groupPlayer) answerTo(s *scriptedServer, word string) []any {
	answer, own := s.about.Answers[word]
	if !own {
		answer = p.answers[word]
	}
	if len(answer) == 0 {
		return nil
	}
	if _, several := answer[0].([]any); !several {
		return answer
	}
	key := s.name + " " + word
	for _, across := range p.scenario.Across {
		if across == s.name {
			key = "across " + word
		}
	}
	p.mu.Lock()
	n := p.arrivals[key]
	p.arrivals[key]++
	p.mu.Unlock()
	return answer[min(n, len(answer)-1)].([]any)
}

func (c *scriptedConn) askedFor(feature protocol.Features) bool {
	c.s.mu.Lock()
	defer c.s.mu.Unlock()
	return c.features&feature != 0
}

// answer plays the answers one after another. Behind a "(close)" it neither answers nor counts what came with the statement
// before.
func (c *scriptedConn) answer() {
	p, closed := c.s.p, false
	for statement := range c.statements {
		if closed {
			continue
		}
		if statement.reset {
			c.inside, c.works = false, nil
			c.write(p.frame("reset", statement.id))
			continue
		}
		word := firstWord(statement.mql)
		if word != "ROLLBACK" {
			c.s.mu.Lock()
			c.s.received = append(c.s.received, word)
			c.s.declared = append(c.s.declared, statement.bounds)
			c.s.mu.Unlock()
		}
		switch word {
		case "BEGIN":
			c.inside = true
		case "COMMIT", "ROLLBACK":
			c.inside = false
		case "SHOW":
			if refusal := c.mayAsk(statement.mql); refusal != "" {
				p.Logf("%s refuses %s: %s", c.s.name, statement.mql, refusal)
				c.write(p.frame("User/INVALID_STATEMENT, nothing in doubt", statement.id))
				continue
			}
		}
		answer := p.answerTo(c.s, word)
		c.takeEffect(word, statement.mql, answer)
		for _, entry := range answer {
			if name, frame := entry.(string); frame {
				if strings.Contains(name, "/STATEMENT_DRAINED") && !c.askedFor(protocol.FeatureStatementDrained) {
					continue
				}
				switch name {
				case "(close)":
					closed = true
					_ = c.nc.Close()
				case "(silent)":
					c.s.silent.Store(true)
				case "(deaf)":
					c.s.mu.Lock()
					c.deaf = true
					c.s.mu.Unlock()
				case "done":
					name = "done, no transaction"
					if c.inside {
						name = "done, in the transaction"
					}
					c.write(p.frame(name, statement.id))
				default:
					c.write(p.frame(name, statement.id))
				}
				continue
			}
			var does struct {
				Push   *groupTells            `json:"push"`
				Change map[string]*groupTells `json:"change"`
				WaitMs int                    `json:"waitMs"`
				Frame  string                 `json:"frame"`
				Times  int                    `json:"times"`
			}
			text, _ := json.Marshal(entry)
			if err := json.Unmarshal(text, &does); err != nil {
				p.Error(err)
			}
			if does.Push != nil {
				c.s.push(p.report(c.s.name, does.Push))
			}
			for name := range does.Change {
				p.servers[name].followed()
			}
			p.change(does.Change)
			if does.Frame != "" {
				c.write(bytes.Repeat(p.frame(does.Frame, statement.id), does.Times))
			}
			time.Sleep(p.ms(does.WaitMs))
		}
	}
}

// takeEffect counts what a statement writes, which one that is refused does not.
func (c *scriptedConn) takeEffect(word, mql string, answer []any) {
	runs := slices.ContainsFunc(answer, func(entry any) bool {
		name, _ := entry.(string)
		return strings.HasPrefix(name, "done") || name == "(close)"
	})
	switch {
	case word == "WORK" && runs:
		c.works = append(c.works, mql)
	case word == "COMMIT" && !runs, word == "ROLLBACK":
		c.works = nil
	}
	if c.inside {
		return
	}
	c.s.p.mu.Lock()
	for _, work := range c.works {
		c.s.p.written[work]++
	}
	c.s.p.mu.Unlock()
	c.works = nil
}

var question = regexp.MustCompile(`^SHOW TRANSACTION OUTCOME '0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13'(?: OPTION\(AGE '(\d+)(ms|s)'(?:, WAIT '(\d+)(ms|s)')?\))?$`)

// mayAsk says what is wrong with a question about a transaction, or nothing.
func (c *scriptedConn) mayAsk(mql string) string {
	c.s.mu.Lock()
	c.s.question = mql
	c.s.mu.Unlock()
	asked := question.FindStringSubmatch(mql)
	if asked == nil {
		return "it is not the question"
	}
	ms := func(number, unit string) int {
		n, _ := strconv.Atoi(number)
		if unit == "s" {
			n *= 1000
		}
		return n
	}
	if c.s.p.asksAtOnce {
		return ""
	}
	if asked[4] == "" && !c.s.about.NeedsNoWait {
		return "it says no time to wait"
	}
	least := max(1, c.s.about.LeastAgeMs)
	if age := ms(asked[1], asked[2]); age < least {
		return fmt.Sprintf("its age is %d ms, less than %d", age, least)
	}
	if wait := time.Duration(ms(asked[3], asked[4])) * time.Millisecond; wait > 5*time.Second || wait > c.s.p.timers.settle {
		return fmt.Sprintf("it waits %v", wait)
	}
	return ""
}
