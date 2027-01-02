// SPDX-License-Identifier: Apache-2.0

package group

import (
	"encoding/binary"
	"flag"
	"fmt"
	"math/rand/v2"
	"slices"
	"testing"
	"time"

	"mnemic.io/go/protocol"
)

var (
	worldCount = flag.Int("worlds", 150, "how many random worlds TestWorlds lets run")
	worldSteps = flag.Int("steps", 200, "how many random things happen in each world")
	worldLog   = flag.Int("log", 60, "how many lines of its log a world that failed shows")
	worldSeed  = flag.Uint64("world", 0, "the only world TestWorlds lets run")
)

// TestWorlds holds the rules to what must always be true, in random worlds: servers that take over, stop, start, move,
// forget, lie and refuse, and a pool around the rules that does what they decide. Then every server behaves, and what
// must become true is checked too.
func TestWorlds(t *testing.T) {
	seeds := make([]uint64, 0, *worldCount)
	for seed := range uint64(*worldCount) {
		seeds = append(seeds, seed+1)
	}
	if *worldSeed != 0 {
		seeds = []uint64{*worldSeed}
	}
	for _, seed := range seeds {
		if !t.Run(fmt.Sprint(seed), func(t *testing.T) { newWorld(t, seed).run(*worldSteps) }) {
			return
		}
	}
}

// machine is one server, with what it knows of its group, which may be old or wrong.
type machine struct {
	id      string
	address Address
	runs    bool
	// silent takes connections and never answers.
	silent    bool
	refuses   Cause
	group     int
	instance  uint32
	starts    int
	number    int64
	knows     truth
	nameless  bool
	staleness uint32
	told      *protocol.GroupReport
}

// conn is a connection of the pool, open to one start of a machine, and the last report on it.
type conn struct {
	link     Link
	machine  *machine
	instance uint32
	start    int
	report   *protocol.GroupReport
}

// truth is what is so of the group, or what a machine takes for it.
type truth struct {
	epoch  int64
	writer string
	// setup counts how often the group was set up, so that no two of its lists have one revision.
	setup    byte
	revision byte
	list     []protocol.GroupServer
}

// flight is a connection that is being opened.
type flight struct {
	link    Link
	call    *Call
	arrives time.Duration
}

type world struct {
	*testing.T
	random   *rand.Rand
	rules    *Rules
	options  Options
	now      time.Duration
	machines []*machine
	truth    truth
	ports    map[Address]string
	flights  []*flight
	log      []string

	// What the pool holds, and what each call was told.
	conns   []*conn
	watches map[*Server]Link
	idle    map[*Server]int
	through map[*Server]int
	began   map[*Server]time.Duration
	checks  map[Address]int
	calls   map[*Call]*asking
	// ran are the calls whose attempts run on the connections they got, and later those that ask once a pause is over.
	ran   []*Call
	works map[*Call]*work
	later []*Call
	// tookWrites are the servers believed to take writes, until each is asked for a sign of life in a short time.
	tookWrites map[*Server]bool

	starts    uint32
	believed  *Server
	highest   int64
	lowSince  time.Duration
	forgotten time.Duration
}

type asking struct {
	since time.Duration
	last  Decision
	told  bool
}

// work is what the attempts of a call's work came to, as the application sees it.
type work struct {
	attempts, conflicts, changes, unwritten int
	// until is when the time of the attempts in a row ends whose server changed, and asks when the next attempt may ask
	// for a server at all.
	until, asks time.Duration
	// failedOn are the servers its attempts ended on, but for conflicts, and paused when those may be asked again.
	failedOn []*Server
	paused   time.Duration
}

func newWorld(t *testing.T, seed uint64) *world {
	w := &world{
		T: t, random: rand.New(rand.NewPCG(seed, 7)), ports: map[Address]string{}, watches: map[*Server]Link{}, idle: map[*Server]int{},
		through: map[*Server]int{}, began: map[*Server]time.Duration{}, checks: map[Address]int{}, calls: map[*Call]*asking{}, works: map[*Call]*work{}, tookWrites: map[*Server]bool{}, lowSince: never, highest: -1, forgotten: never,
	}
	count := 1 + w.random.IntN(4)
	for i := range count {
		id := string(rune('a' + i))
		m := &machine{id: id, address: address(id), group: 1}
		w.machines = append(w.machines, m)
		w.ports[m.address] = id
	}
	w.truth = truth{epoch: 5, writer: "a", revision: 10, list: w.list(w.machines)}
	for _, m := range w.machines {
		w.start(m)
		m.knows = w.truth
	}
	addresses := []Address{}
	for _, m := range w.machines {
		if w.random.IntN(3) > 0 {
			addresses = append(addresses, m.address)
		}
	}
	// A forwarded address, behind which any of the machines may be.
	if w.random.IntN(2) == 0 {
		w.ports[address("v")] = w.any().id
		addresses = append(addresses, address("v"))
	}
	if len(addresses) == 0 {
		addresses = []Address{address("a")}
	}
	w.options = Options{Addresses: addresses, OwnWrites: true, Timers: DefaultTimers(), Wait: func() float64 { return 0.5 + w.random.Float64()/2 }}
	if w.random.IntN(4) == 0 {
		w.options.Group = groupID(1)
	}
	if len(addresses) == 1 && w.random.IntN(4) == 0 {
		w.options.Direct = true
	}
	w.rules = NewRules(w.options)
	w.note("given %v, direct %t, group %v", addresses, w.options.Direct, w.options.Group != protocol.UUID{})
	t.Cleanup(func() {
		if t.Failed() {
			for _, line := range w.log[max(0, len(w.log)-*worldLog):] {
				t.Log(line)
			}
		}
	})
	return w
}

func (w *world) note(format string, args ...any) {
	w.log = append(w.log, fmt.Sprintf("%8d ", w.now.Milliseconds())+fmt.Sprintf(format, args...))
}

func (w *world) any() *machine { return w.machines[w.random.IntN(len(w.machines))] }

func (w *world) machine(id string) *machine {
	return w.machines[slices.IndexFunc(w.machines, func(m *machine) bool { return m.id == id })]
}

func (w *world) list(machines []*machine) []protocol.GroupServer {
	var list []protocol.GroupServer
	for _, m := range machines {
		list = append(list, protocol.GroupServer{ID: m.id, Host: m.address.Host, Port: uint16(m.address.Port)})
	}
	return list
}

func (w *world) start(m *machine) {
	w.starts++
	m.starts++
	m.runs, m.instance, m.number, m.told = true, w.starts, 0, nil
}

// report is what a machine tells now, the same as before while nothing it tells has changed.
func (w *world) report(m *machine) *protocol.GroupReport {
	if m.group == 0 {
		return nil
	}
	r := &protocol.GroupReport{
		GroupID: groupID(m.group), Epoch: m.knows.epoch, Revision: [16]byte{14: m.knows.revision, 15: m.knows.setup}, StalenessMs: m.staleness,
		Servers: m.knows.list, Self: -1, Writable: -1, Flags: protocol.GroupAnswersOutcomes,
	}
	binary.BigEndian.PutUint32(r.Instance[:], m.instance)
	for i, s := range r.Servers {
		if s.ID == m.id && !m.nameless {
			r.Self = i
		}
		if s.ID == m.knows.writer {
			r.Writable = i
		}
	}
	if r.Self >= 0 {
		r.Flags |= protocol.GroupServesCurrentReads | protocol.GroupServesStaleReads
		if r.Self == r.Writable {
			r.Flags |= protocol.GroupTakesWrites
		}
	}
	if m.told != nil {
		r.Number = m.told.Number
		if fmt.Sprint(*r) == fmt.Sprint(*m.told) {
			return m.told
		}
	}
	m.number++
	r.Number, m.told = m.number, r
	return r
}

func (w *world) run(steps int) {
	for range steps {
		w.happen()
		w.pass(time.Duration(w.random.IntN(3) * w.random.IntN(700) * int(time.Millisecond)))
		if w.Failed() {
			return
		}
	}
	w.quiet()
	w.behave()
	w.end()
}

// quiet lets time pass while nothing happens: no address may be checked again and again.
func (w *world) quiet() {
	w.note("nothing happens from now on")
	w.pass(90 * time.Second)
	clear(w.checks)
	w.pass(30 * time.Second)
	for address, n := range w.checks {
		// A server that stays Down is checked each 5 to 10 s, one that is Refused each 10 s, and two may share an address.
		if n > 14 {
			w.Errorf("%v was checked %d times in 30 s in which nothing happened", address, n)
		}
	}
}

// happen lets one random thing happen.
func (w *world) happen() {
	switch m := w.any(); w.random.IntN(33) {
	case 0, 1:
		if m.runs {
			w.note("%s stops", m.id)
			m.runs = false
			w.cut(m)
		}
	case 2, 3, 4:
		if !m.runs {
			w.start(m)
			m.nameless = w.random.IntN(3) == 0
			if m.nameless || w.random.IntN(3) == 0 {
				m.knows = truth{}
			}
			w.note("%s starts as %d, nameless %t", m.id, m.instance, m.nameless)
		}
	case 5, 6:
		w.truth.epoch++
		w.truth.writer = m.id
		w.note("%s takes writes in epoch %d", m.id, w.truth.epoch)
		w.learn(m)
	case 7, 8, 9, 10:
		w.learn(m)
	case 11:
		w.change()
	case 12:
		m.silent = !m.silent
		w.note("%s is silent: %t", m.id, m.silent)
	case 13:
		m.refuses = []Cause{None, None, None, Credentials, Certificate, ConnectRefused, ConnectBusy}[w.random.IntN(7)]
		w.note("%s refuses: %v", m.id, m.refuses)
	case 14:
		if _, forwarded := w.ports[address("v")]; forwarded {
			w.ports[address("v")] = m.id
			w.note("v leads to %s", m.id)
		}
	case 15:
		if w.random.IntN(4) == 0 {
			m.group = w.random.IntN(3)
			w.note("%s is of group %d", m.id, m.group)
			w.push(m)
		}
	case 16:
		if w.random.IntN(8) == 0 {
			w.truth.epoch, w.truth.writer, w.truth.revision = int64(1+w.random.IntN(3)), m.id, byte(1+w.random.IntN(20))
			w.truth.setup++
			w.note("the group is set up again: epoch %d, revision %d, %s takes writes", w.truth.epoch, w.truth.revision, m.id)
			for _, m := range w.machines {
				w.start(m)
				m.group = 1
				w.cut(m)
				w.learn(m)
			}
		}
	case 17:
		m.staleness = []uint32{0, 1000, 60_000, protocol.StalenessUnknown}[w.random.IntN(4)]
		w.push(m)
	case 18:
		for s, link := range w.watches {
			if s.ID == m.id {
				w.note("the watch of %s ends", m.id)
				delete(w.watches, s)
				w.rules.Failed(w.now, link, []Cause{WatchEnded, Ping}[w.random.IntN(2)], nil)
				break
			}
		}
	case 19, 20, 21, 22:
		w.used()
	case 23:
		w.write()
	case 25, 26, 27, 28:
		w.attemptEnds()
	case 24:
		if m.runs && w.truth.writer != m.id {
			// Two servers that take writes in one epoch break the protocol.
			m.knows = w.truth
			m.knows.writer = m.id
			w.note("%s says that it takes writes too, in epoch %d", m.id, m.knows.epoch)
			w.push(m)
		}
	default:
		w.ask()
	}
	w.act()
}

func (w *world) learn(m *machine) {
	if m.runs {
		m.knows, m.nameless = w.truth, false
		w.note("%s learns epoch %d revision %d", m.id, m.knows.epoch, m.knows.revision)
		w.push(m)
	}
}

// change adds, removes or moves a machine in the list.
func (w *world) change() {
	w.truth.revision++
	m := w.any()
	switch in := slices.ContainsFunc(w.truth.list, func(s protocol.GroupServer) bool { return s.ID == m.id }); {
	case w.random.IntN(2) == 0:
		delete(w.ports, m.address)
		m.address.Host = fmt.Sprintf("%s%d.test", m.id, w.truth.revision)
		w.ports[m.address] = m.id
		w.cut(m)
		w.note("%s moves to %v", m.id, m.address)
		if in {
			w.truth.list = slices.Clone(w.truth.list)
			w.truth.list[slices.IndexFunc(w.truth.list, func(s protocol.GroupServer) bool { return s.ID == m.id })].Host = m.address.Host
		}
	case in && len(w.truth.list) > 1 && w.truth.writer != m.id:
		w.truth.list = slices.DeleteFunc(slices.Clone(w.truth.list), func(s protocol.GroupServer) bool { return s.ID == m.id })
		w.note("%s leaves the list", m.id)
	case !in:
		w.truth.list = append(slices.Clone(w.truth.list), w.list([]*machine{m})...)
		w.note("%s joins the list", m.id)
	}
}

// push has every watch of a machine read its newest report.
func (w *world) push(m *machine) {
	if !m.runs || m.silent {
		return
	}
	for s, link := range w.watches {
		if w.watches[s] == link && w.ports[link.Address] == m.id {
			link.Pushed = true
			answered, _ := w.rules.Report(w.now, link, w.report(m))
			w.note("the watch at %v reads the report of %s", link.Address, m.id)
			w.act()
			if _, still := w.watches[s]; still && answered != nil && answered != s {
				w.Errorf("a push made the watch of %s one of %s", name(s), name(answered))
			}
		}
	}
}

// used has one of the pool's connections read a report: the newest of its machine, or the last that an earlier start
// left there.
func (w *world) used() {
	if len(w.conns) == 0 {
		return
	}
	c := w.conns[w.random.IntN(len(w.conns))]
	if c.machine.starts > c.start+3 {
		// The client remembers the last four starts that were replaced.
		return
	}
	if c.machine.runs && c.machine.instance == c.instance {
		c.report = w.report(c.machine)
	}
	w.note("a connection of %s at %v reads a report of start %d", name(c.link.Server), c.link.Address, c.instance)
	r, s := w.rules, c.link.Server
	old := c.report != nil && c.report.Self >= 0 && slices.Contains(s.replaced, c.report.Instance)
	writable, epoch, last := r.Writable(), r.epoch, s.last
	c.link.Pushed = true
	r.Report(w.now, c.link, c.report)
	if old && s.ID == c.machine.id && c.machine.group == 1 && (r.Writable() != writable || r.epoch != epoch || s.last != last) {
		w.Errorf("a report of a start of %s that was replaced changed what the client knows", s.ID)
	}
}

func (w *world) write() {
	if s := w.rules.Writable(); s != nil {
		w.rules.Positioned(w.now, "shop", w.now.Milliseconds(), false, w.now)
		if highest, ok := w.rules.Highest("SHOP"); !ok || highest < w.now.Milliseconds() {
			w.Errorf("a write was answered with the position %d, and the client knows %d", w.now.Milliseconds(), highest)
		}
	}
}

// cut ends every connection of a machine.
func (w *world) cut(m *machine) {
	for s, link := range w.watches {
		if w.ports[link.Address] == m.id || s.ID == m.id {
			delete(w.watches, s)
			w.rules.Failed(w.now, link, Ended, nil)
			w.act()
		}
	}
}

// ask has a call ask for a server.
func (w *world) ask() {
	call := &Call{Reads: Reads(w.random.IntN(5)), Database: "shop", Draw: [2]float64{w.random.Float64(), w.random.Float64()}}
	if w.random.IntN(2) == 0 {
		call.Stale, call.StalenessMs = true, uint32(w.random.IntN(10_000))
	}
	for _, s := range w.rules.Servers() {
		if w.random.IntN(6) == 0 {
			call.FailedOn = append(call.FailedOn, s)
		}
	}
	w.note("a call asks, reads %d", call.Reads)
	w.works[call] = &work{attempts: 1 + w.random.IntN(5)}
	w.choose(call)
}

func (w *world) choose(call *Call) {
	asking := &asking{since: w.now}
	w.calls[call] = asking
	w.rules.Choose(w.now, call)
	w.act()
	if !asking.told {
		w.Error("a call that asked was told nothing")
	}
}

// attemptEnds has an attempt that ran end, and holds what follows to the model.
func (w *world) attemptEnds() {
	if len(w.ran) == 0 {
		return
	}
	at := w.random.IntN(len(w.ran))
	call := w.ran[at]
	w.ran = slices.Delete(w.ran, at, at+1)
	of := w.works[call]
	delete(w.works, call)
	server, _, _ := call.Given()
	next := []Next{Again, ServerChanged, ServerChanged, ServerChanged, Uncounted, Uncounted, OnWritable, Fail}[w.random.IntN(8)]
	if next == OnWritable && (!call.mayRead() || call.OnWritable) {
		next = Fail
	}
	limits := Limits{Attempts: of.attempts, PauseFirst: 5 * time.Millisecond, PauseMost: 50 * time.Millisecond}
	follows, most := false, time.Duration(0)
	step := func(first, most time.Duration, n int) time.Duration {
		return min(most, first*time.Duration(1<<min(n-1, 20)))
	}
	timers := w.options.Timers
	switch next {
	case Again:
		of.conflicts++
		of.changes, of.unwritten, of.paused = 0, 0, 0
		follows, most = of.conflicts < of.attempts, step(limits.PauseFirst, limits.PauseMost, of.conflicts)
	case ServerChanged:
		if of.changes++; of.changes == 1 {
			of.until = w.now + timers.Select
		}
		of.unwritten = 0
		follows, most = of.attempts > 1 && w.now < of.until, step(timers.PauseFirst, timers.PauseMost, of.changes)
	case Uncounted:
		if follows = true; of.unwritten != 0 {
			most = step(timers.PauseFirst, timers.PauseMost, of.unwritten)
		}
		of.unwritten++
	case OnWritable:
		follows, of.unwritten, of.paused = true, 0, 0
	}
	pause, again := w.rules.Ended(w.now, call, next, w.random.Float64(), limits)
	w.note("an attempt on %s ends with %d, and another follows after %v: %t", name(server), next, pause, again)
	switch {
	case again != follows:
		w.Errorf("after the end %d another attempt follows: %t, and the work is %+v", next, again, of)
	case pause < 0 || pause > most || (pause == most && most != 0):
		w.Errorf("after the end %d comes a pause of %v, more than %v", next, pause, most)
	}
	w.act()
	if !again {
		return
	}
	if next != Again && !slices.Contains(of.failedOn, server) {
		of.failedOn = append(of.failedOn, server)
	}
	after := &Call{Reads: call.Reads, Stale: call.Stale, StalenessMs: call.StalenessMs, Database: "shop", Draw: call.Draw, GoesOnFrom: call}
	w.works[after] = of
	if next == Again {
		of.asks = w.now + pause
		w.later = append(w.later, after)
		return
	}
	if next != OnWritable {
		of.paused = w.now + pause
	}
	w.choose(after)
	if after.GoesOnFrom != nil {
		w.Error("a call holds the one before it")
	}
}

// pauseOver has those ask whose pause after a conflict is over.
func (w *world) pauseOver() {
	for _, call := range slices.Clone(w.later) {
		if w.works[call].asks <= w.now {
			w.later = slices.DeleteFunc(w.later, func(other *Call) bool { return other == call })
			w.choose(call)
		}
	}
}

// pass lets time go by, with every timer and every connection that arrives at its own time.
func (w *world) pass(d time.Duration) {
	for until := w.now + d; ; {
		next, what := until, (*flight)(nil)
		if due, ok := w.rules.Next(); ok && due < next {
			next = due
		}
		for _, f := range w.flights {
			if f.arrives < next || (f.arrives == next && what == nil) {
				next, what = f.arrives, f
			}
		}
		w.now = max(w.now, next)
		w.rules.Advance(w.now)
		w.act()
		w.pauseOver()
		if w.Failed() {
			return
		}
		if what != nil && slices.Contains(w.flights, what) {
			w.arrive(what)
		} else if what == nil && w.now >= until {
			return
		}
	}
}

func (w *world) fly(link Link, call *Call) {
	arrives := w.now + time.Duration(1+w.random.IntN(40))*time.Millisecond
	if id, open := w.ports[link.Address]; open && w.machine(id).silent {
		arrives = w.now + 30*time.Second
	}
	w.flights = append(w.flights, &flight{link, call, arrives})
}

// arrive is the end of an opening: an answer or a failure.
func (w *world) arrive(f *flight) {
	w.flights = slices.DeleteFunc(w.flights, func(other *flight) bool { return other == f })
	id, open := w.ports[f.link.Address]
	why := Opening
	if open {
		if m := w.machine(id); m.runs && !m.silent {
			why = m.refuses
		}
	}
	if why == ConnectRefused && (f.call == nil || f.link.Through) {
		// A watch asks for no database, and a server that carries a call on refuses it by not opening the connection.
		why = None
		if f.call != nil {
			why = Opening
		}
	}
	if why != None {
		w.note("%v at %v fails: %v", name(f.link.Server), f.link.Address, why)
		before := f.link.Server.state
		w.rules.Failed(w.now, f.link, why, f.call)
		if s := f.link.Server; why == ConnectBusy && (before == Up || f.call != nil) && s.state != before {
			w.Errorf("a Connect refused for now made %s %v", name(s), s.state)
		}
		if why == ConnectBusy && f.call != nil && !f.link.Through && w.calls[f.call] != nil {
			if given, _, through := f.call.Given(); !through && given != nil && given == f.link.Server && !w.rules.single() {
				w.Errorf("a call asks %s again without a pause", name(given))
			}
		}
		if why == ConnectRefused {
			if f.link.Server.state != before {
				w.Errorf("a refused Connect made %s %v", name(f.link.Server), f.link.Server.state)
			}
			if given, _, through := f.call.Given(); !through && given != nil && given == f.link.Server && w.calls[f.call] != nil && !w.rules.single() && !given.says(protocol.GroupTakesWrites) {
				w.Errorf("a call goes again to %s, which refused its Connect", name(given))
			}
		}
		w.act()
		return
	}
	report := w.report(w.machine(id))
	givenUp := f.link.Check != 0 && f.link.Server.check != f.link.Check
	s, watch := w.rules.Report(w.now, f.link, report)
	if givenUp && (s != nil || watch) {
		w.Errorf("a check that was given up led to %s", name(s))
	}
	w.note("%v at %v is answered by %s, a watch %t", name(f.link.Server), f.link.Address, id, watch)
	if watch {
		if old, both := w.watches[s]; both {
			w.Errorf("%s has two watches, %d and %d", name(s), old.Check, f.link.Check)
		}
		link := f.link
		link.Server = s
		w.watches[s] = link
	}
	w.act()
	if f.call != nil {
		w.connected(f, s)
	}
}

// connected uses the connection a call waited for, unless the call was told something else since.
func (w *world) connected(f *flight, s *Server) {
	given, at, through := f.call.Given()
	asking := w.calls[f.call]
	if asking == nil || given != f.link.Server || !at.Same(f.link.Address) || through != f.link.Through || (!through && s != given) {
		if s != nil && s.state == Up && w.rules.knows(s) {
			w.idle[s]++
		}
		if asking != nil && given == f.link.Server && at.Same(f.link.Address) && through == f.link.Through && s != given {
			w.Errorf("a call was given %s, and the connection is one of another", name(given))
		}
		return
	}
	if m := w.machine(w.ports[f.link.Address]); !through && m.told != nil {
		w.conns = append(w.conns, &conn{f.link, m, m.instance, m.starts, m.told})
	}
	delete(w.calls, f.call)
	w.rules.Left(f.call)
	w.ran = append(w.ran, f.call)
	w.idle[s]++
	w.rules.InUse(s, w.random.IntN(5))
}

// act does what the rules decided, as the pool does, and checks what must always be true.
func (w *world) act() {
	for _, d := range w.rules.Take() {
		switch d.Action {
		case Check:
			w.note("check %d of %s at %v", d.Check, name(d.Server), d.Address)
			if last, before := w.began[d.Server]; before && w.now-last < w.options.Timers.CheckGap {
				w.Errorf("%s was checked %v after the last time", name(d.Server), w.now-last)
			}
			w.began[d.Server] = w.now
			w.checks[d.Address]++
			w.fly(Link{Server: d.Server, Address: d.Address, Check: d.Check}, nil)
		case StopCheck:
			// The answer of a check that was given up may still arrive.
			if w.random.IntN(2) == 0 {
				w.flights = slices.DeleteFunc(w.flights, func(f *flight) bool { return f.link.Check == d.Check })
			}
		case CloseWatch:
			w.note("the watch of %s is closed", name(d.Server))
			delete(w.watches, d.Server)
		case SendPing:
			if _, open := w.watches[d.Server]; open && w.random.IntN(4) > 0 {
				w.rules.Pong(w.now, d.Server, time.Duration(w.random.IntN(60))*time.Millisecond)
			}
		case CloseIdle:
			w.idle[d.Server] = 0
		case CloseThrough:
			w.through[d.Server] = 0
		case ProbeShort:
			w.note("%s is asked for a sign of life", name(d.Server))
			if !w.tookWrites[d.Server] {
				w.Errorf("%s is asked for a sign of life, and did not take writes since the last time", name(d.Server))
			}
			delete(w.tookWrites, d.Server)
			if next := w.rules.namedID(); next == d.Server.ID {
				w.Errorf("%s is asked for a sign of life, and %q takes writes", name(d.Server), next)
			}
		case Forget:
			w.note("%s is forgotten", name(d.Server))
			w.idle[d.Server] = 0
		case Give:
			w.given(d)
		}
	}
	if rest := w.rules.Take(); len(rest) != 0 {
		// A Pong the pool answered with at once may change what is drawn, and nothing else.
		for _, d := range rest {
			if d.Action != Changed {
				w.Errorf("a Pong led to the decision %d", d.Action)
			}
		}
	}
	w.hold()
}

func (w *world) given(d Decision) {
	asking := w.calls[d.Call]
	if asking == nil {
		w.Errorf("a call that has left was told %v", d)
		return
	}
	asking.last, asking.told = d, true
	of := w.works[d.Call]
	switch {
	case d.End != None:
		w.note("a call ends: %v", d.End)
		delete(w.calls, d.Call)
		if d.End == Last && of.changes+of.unwritten+of.conflicts == 0 {
			w.Error("a call ends with the failure of the attempt before it, and there was none")
		}
		if of.changes != 0 && w.now > max(of.until, asking.since) && !w.rules.single() {
			w.Errorf("a call ends at %v, and the time of its row did at %v", w.now, of.until)
		}
	case d.Server == nil:
		w.note("a call waits")
	default:
		w.note("a call gets %s at %v, through it %t", name(d.Server), d.Address, d.Through)
		if w.now < of.paused && slices.Contains(of.failedOn, d.Server) && !w.rules.single() {
			w.Errorf("a call gets %s, which its work failed on, and pauses until %v", name(d.Server), of.paused)
		}
		if d.Through {
			w.through[d.Server]++
		}
		w.fly(Link{Server: d.Server, Address: d.Address, Through: d.Through}, d.Call)
	}
}

// fits is what must be true of a server that a call holds.
func (w *world) fits(call *Call) {
	s, at, through := call.Given()
	switch r := w.rules; {
	case r.single():
	case r.Phase() != Following:
		w.Errorf("a call holds a server while the group is %v", r.Phase())
	case s.state != Up || !r.knows(s) || !has(s.ring(), at):
		w.Errorf("a call holds %s at %v, which is %v", name(s), at, s.state)
	case s.last.Epoch != w.highest:
		w.Errorf("a call holds %s of epoch %d, and another said %d", name(s), s.last.Epoch, w.highest)
	case through:
		if r.Writable() != nil || s.says(protocol.GroupTakesWrites) || !call.mayWrite() {
			w.Errorf("%s carries a call on that needs nobody to", name(s))
		}
	case s.says(protocol.GroupTakesWrites):
		if !call.mayWrite() {
			w.Errorf("a read for servers that only read holds %s", name(s))
		}
	case !call.mayRead() || !names(r.list, s.ID):
		w.Errorf("a call holds %s, which only reads or is in no list", name(s))
	case !call.Stale && !s.says(protocol.GroupServesCurrentReads), call.Stale && (s.last.StalenessMs > max(2000, call.StalenessMs)):
		w.Errorf("a read holds %s, which does not serve it", name(s))
	}
}

// hold checks what must be true at any time.
func (w *world) hold() {
	r := w.rules
	if due, ok := r.Next(); ok && due <= w.now {
		w.Errorf("something is still due at %v", due)
	}
	w.epochs()
	ids := map[string]bool{}
	for _, s := range r.Servers() {
		if s.ID != "" && ids[s.ID] {
			w.Errorf("the client knows %s twice", s.ID)
		}
		ids[s.ID] = true
		if link, open := w.watches[s]; open != (s.watch != 0) || (open && link.Check != s.watch) {
			w.Errorf("the pool holds the watch %d of %s, and the rules %d", link.Check, name(s), s.watch)
		}
		if s.watch != 0 && s.state != Up {
			w.Errorf("%s has a watch and is %v", name(s), s.state)
		}
		if (s.state == Down || s.state == Refused) && w.idle[s] != 0 && !r.single() {
			w.Errorf("%s is %v and has %d idle connections", name(s), s.state, w.idle[s])
		}
		if s.state == Suspect && s.check == 0 && r.checkDue(s) > s.begun+w.options.Timers.CheckGap && !r.single() && !r.closed {
			w.Errorf("%s is Suspect and is checked only at %v", name(s), r.checkDue(s))
		}
		if !has(s.ring(), s.at) {
			w.Errorf("%s is reached at %v, which is none of its addresses %v", name(s), s.at, s.ring())
		}
	}
	for s := range w.watches {
		if !r.knows(s) {
			w.Errorf("the pool holds a watch of %s, which the client forgot", name(s))
		}
	}
	for _, given := range w.options.Addresses {
		n := 0
		for _, s := range r.Servers() {
			if has(s.given, given) {
				n++
			}
		}
		if n != 1 && !r.closed {
			w.Errorf("%v leads to %d servers", given, n)
		}
	}
	if !r.options.Direct && !r.closed {
		for _, listed := range r.list {
			if !ids[listed.ID] {
				w.Errorf("the list names %s, which the client does not know", listed.ID)
			}
		}
	}
	for call, asking := range w.calls {
		if s, _, _ := call.Given(); s != nil {
			w.fits(call)
		} else if r.split() {
			w.Error("a call waits while the group is split")
		} else if s := r.pick(call); s != nil {
			w.Errorf("a call waits, and %s fits it", name(s))
		} else if s := r.carrier(call); s != nil {
			w.Errorf("a call waits, and %s would carry it on", name(s))
		}
		if !r.single() && w.now > asking.since+2*w.options.Timers.Select {
			w.Errorf("a call asks since %v", asking.since)
		}
		if of := w.works[call]; !r.single() && of.changes != 0 && w.now >= of.until {
			w.Errorf("a call still asks, and the time of its row ended at %v", of.until)
		}
	}
	if len(r.calls) != len(w.calls) {
		w.Errorf("the rules hold %d calls, and %d ask", len(r.calls), len(w.calls))
	}
}

// epochs checks who takes writes, and that an epoch is given up only when the group started again.
func (w *world) epochs() {
	r := w.rules
	if r.options.Direct || r.closed {
		return
	}
	if r.epoch < w.highest && (w.lowSince == never || w.now-w.lowSince < 2*r.timers.Heartbeat) {
		w.Errorf("the client gave up epoch %d for %d, and a server that takes writes spoke since %v", w.highest, r.epoch, w.lowSince)
	}
	w.highest = r.epoch
	s := r.Writable()
	if s != nil && (s.state != Up || !s.says(protocol.GroupTakesWrites) || s.last.Epoch != r.epoch) {
		w.Errorf("%s is believed to take writes", name(s))
	}
	if w.believed != s && w.believed != nil && r.knows(w.believed) && r.claims(w.believed) {
		w.Errorf("%s was believed and still takes writes, and the client believes another", name(w.believed))
	}
	w.believed = s
	if s != nil {
		clear(w.tookWrites)
		w.tookWrites[s] = true
	}
	low := false
	for _, s := range r.Servers() {
		low = low || (s.state == Up && s.says(protocol.GroupTakesWrites) && s.last.Epoch < r.epoch)
	}
	if !low {
		w.lowSince = never
	} else if w.lowSince == never {
		w.lowSince = w.now
	}
}

// behave has every server behave from now on: the client then knows them all, and a write goes to the right one.
func (w *world) behave() {
	w.note("from now on everything behaves")
	// What ran before is of no interest any more, and nobody asks later.
	w.ran, w.later = nil, nil
	w.truth.epoch, w.truth.revision, w.truth.writer = w.truth.epoch+1, w.truth.revision+1, w.any().id
	w.truth.list = w.list(w.machines)
	for _, m := range w.machines {
		// Its first address leads to it again, since a client may know no other.
		w.ports[address(m.id)] = m.id
		m.silent, m.refuses, m.group, m.staleness = false, None, 1, 0
		if !m.runs {
			w.start(m)
		}
		w.learn(m)
	}
	w.rules.Start(w.now)
	w.act()
	w.pass(80 * time.Second)
	if w.Failed() {
		return
	}
	if first, told := w.rules.Group(); w.options.Direct || (told && first != groupID(1)) {
		// A client stays with the first group it met, though that was a mistake.
		return
	}
	if w.rules.single() {
		w.ask()
		w.pass(time.Second)
	}
	if w.rules.Phase() != Following {
		w.Errorf("every server behaves, and the group is %v", w.rules.Phase())
		return
	}
	w.pass(20 * time.Second)
	for _, m := range w.machines {
		s := w.rules.byID(m.id)
		if s == nil || s.state != Up || !s.listed || s.watch == 0 {
			w.Errorf("every server behaves, and the client does not have %s up, in its list and watched: %+v", m.id, s)
		}
	}
	if s := w.rules.Writable(); s == nil || s.ID != w.truth.writer {
		w.Errorf("%s takes writes in epoch %d, and the client believes %+v of epoch %d", w.truth.writer, w.truth.epoch, s, w.rules.epoch)
	}
	if len(w.calls) != 0 {
		w.Errorf("%d calls still wait", len(w.calls))
	}
}

// end closes the pool: nothing that was under way changes anything any more.
func (w *world) end() {
	if w.Failed() {
		return
	}
	w.ask()
	w.used()
	w.act()
	w.rules.Close(w.now)
	w.act()
	if len(w.calls) != 0 || len(w.watches) != 0 {
		w.Errorf("the pool is closed, and %d calls and %d watches are left", len(w.calls), len(w.watches))
	}
	for _, f := range w.flights {
		w.rules.Failed(w.now, f.link, Opening, f.call)
		w.rules.Report(w.now, f.link, w.report(w.machines[0]))
	}
	w.rules.Advance(w.now + time.Hour)
	if _, due := w.rules.Next(); due || len(w.rules.Take()) != 0 {
		w.Error("the pool is closed, and the rules still want something")
	}
}
