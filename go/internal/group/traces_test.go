// SPDX-License-Identifier: Apache-2.0

package group

import (
	"encoding/hex"
	"encoding/json"
	"fmt"
	"maps"
	"reflect"
	"slices"
	"strings"
	"testing"
	"time"

	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

// file is the kit's group-rules.json.
type file struct {
	Timers map[string]int64 `json:"timers"`
	Traces []*trace         `json:"traces"`

	SentAgain   []map[string]any `json:"sentAgain"`
	KeepsServer []string         `json:"keepsServer"`
	Settled     []struct {
		Answer      *string  `json:"answer"`
		Lost        bool     `json:"lost"`
		Refused     []string `json:"refused"`
		NotAnswered bool     `json:"notAnswered"`
		Next        string   `json:"next"`
	} `json:"settled"`
	Positions []struct {
		Text     string `json:"text"`
		Valid    *bool  `json:"valid"`
		Group    int    `json:"group"`
		Value    string `json:"value"`
		Database string `json:"database"`
	} `json:"positions"`
}

type trace struct {
	Name    string   `json:"name"`
	Given   []string `json:"given"`
	Servers []listed `json:"servers"`
	Random  *float64 `json:"random"`
	Options struct {
		Direct             bool  `json:"direct"`
		Group              int   `json:"group"`
		OwnWrites          *bool `json:"ownWrites"`
		TrustsFingerprints bool  `json:"trustsFingerprints"`
		Watches            *bool `json:"watches"`
	} `json:"options"`
	Steps []*step `json:"steps"`
}

// listed is a server of a list: "b", "b@x", or an object that holds its fingerprint too.
type listed struct {
	id, at, fingerprint string
}

func (l *listed) UnmarshalJSON(data []byte) error {
	var name string
	if data[0] == '{' {
		var object struct{ Server, Fingerprint string }
		if err := json.Unmarshal(data, &object); err != nil {
			return err
		}
		name, l.fingerprint = object.Server, object.Fingerprint
	} else if err := json.Unmarshal(data, &name); err != nil {
		return err
	}
	id, at, moved := strings.Cut(name, "@")
	if !moved {
		at = id
	}
	l.id, l.at = id, at
	return nil
}

type step struct {
	At     int64                  `json:"at"`
	Start  bool                   `json:"start"`
	Wait   bool                   `json:"wait"`
	Close  bool                   `json:"close"`
	Report *reportStep            `json:"report"`
	None   *struct{ From string } `json:"noReport"`
	Failed *struct {
		Server, By string
		Call       int
	} `json:"failed"`
	Pong *struct {
		From        string
		RoundTripMs float64
	} `json:"pong"`
	InUse  map[string]int `json:"inUse"`
	Choose *struct {
		Call, GoesOnFrom int
		asked
	} `json:"choose"`
	Left  *struct{ Call int } `json:"left"`
	Pause *struct {
		asked
		Attempt int
		Unit    float64
	} `json:"pause"`
	Position *struct {
		Database string
		Value    *int64
		Current  bool
		SentAt   *int64
		Lost     bool
	} `json:"position"`
	Then map[string]any `json:"then"`
}

type asked struct {
	Reads       string
	StalenessMs *uint32
	After       string
	Database    string
	FailedOn    []string
	Draw        [2]float64
}

type reportStep struct {
	From        string    `json:"from"`
	Group       *int      `json:"group"`
	Revision    *int      `json:"revision"`
	Instance    *int      `json:"instance"`
	Number      *int64    `json:"number"`
	Epoch       int64     `json:"epoch"`
	Flags       []string  `json:"flags"`
	StalenessMs optional  `json:"stalenessMs"`
	Reason      string    `json:"reason"`
	Servers     *[]listed `json:"servers"`
	Self        optional  `json:"self"`
	Writable    string    `json:"writable"`
	Over        string    `json:"over"`
	OpenedFor   string    `json:"openedFor"`
}

// optional tells a member that is null from one that is left out.
type optional struct {
	given bool
	value any
}

func (o *optional) UnmarshalJSON(data []byte) error {
	o.given = true
	return json.Unmarshal(data, &o.value)
}

func groupID(n int) protocol.UUID {
	return protocol.UUID{6: 0x40, 8: 0x80, 15: byte(n)}
}

func address(letter string) Address {
	return Address{letter + ".test", 5150}
}

func letter(a Address) string {
	return strings.TrimSuffix(a.Host, ".test")
}

// name is a server by its id, or by its address until it has one.
func name(s *Server) string {
	if s.ID == "" {
		return letter(s.at)
	}
	return s.ID
}

func nameAt(s *Server, at Address) string {
	if name(s) == letter(at) {
		return name(s)
	}
	return name(s) + "@" + letter(at)
}

// player plays one trace.
type player struct {
	*testing.T
	trace   *trace
	rules   *Rules
	calls   map[int]*Call
	numbers map[string]int64
	checks  map[*Server]Address
}

func ms(n int64) time.Duration { return time.Duration(n) * time.Millisecond }

func timersOf(times map[string]int64) Timers {
	return Timers{
		Heartbeat: ms(times["heartbeatMs"]), CheckGap: ms(times["checkGapMs"]), DownFirst: ms(times["downFirstMs"]),
		DownMost: ms(times["downMostMs"]), Refused: ms(times["refusedMs"]), Select: ms(times["selectMs"]),
		LatencyWindow: ms(times["latencyWindowMs"]), StaleFloor: ms(times["staleFloorMs"]), PauseFirst: ms(times["pauseFirstMs"]),
		PauseMost: ms(times["pauseMostMs"]), Attempts: int(times["attempts"]),
	}
}

// TestKitTraces plays the traces of group-rules.json. This client always has background work, so it passes over those
// for one without watches.
func TestKitTraces(t *testing.T) {
	var kitFile file
	kit.Read(t, "group-rules.json", &kitFile)
	timers := timersOf(kitFile.Timers)
	if timers != DefaultTimers() {
		t.Errorf("the timers are %+v, the kit's %+v", DefaultTimers(), timers)
	}
	played := 0
	for _, trace := range kitFile.Traces {
		if trace.Options.Watches != nil && !*trace.Options.Watches {
			continue
		}
		played++
		t.Run(trace.Name, func(t *testing.T) { play(t, trace, timers) })
	}
	if played < 128 {
		t.Errorf("%d traces were played, fewer than the 128 of the kit this client was written to", played)
	}
}

// TestASuspectServerIsCheckedAtOnce plays what no trace of the kit holds: a server without a place for its watch works
// on, and when a connection to it ends then, it is checked at once and not when its watch was to be opened again.
func TestASuspectServerIsCheckedAtOnce(t *testing.T) {
	var own trace
	if err := json.Unmarshal([]byte(`{"given": ["a", "b"], "servers": ["a", "b"], "steps": [
		{"at": 0, "start": true, "then": {"check": ["a", "b"]}},
		{"at": 1, "report": {"from": "a", "epoch": 7, "flags": ["writes", "reads", "staleReads"]}, "then": {"writable": "a"}},
		{"at": 2, "report": {"from": "b", "epoch": 7, "flags": ["reads", "staleReads"], "writable": "a"}, "then": {}},
		{"at": 2000, "failed": {"server": "a", "by": "watchEnded"}, "then": {"check": ["a"]}},
		{"at": 2003, "failed": {"server": "a", "by": "connectBusy"}, "then": {"states": {"a": "Up"}, "check": []}},
		{"at": 2503, "wait": true, "then": {"check": ["a"]}},
		{"at": 2504, "failed": {"server": "a", "by": "connectBusy"}, "then": {"states": {"a": "Up"}, "check": []}},
		{"at": 3100, "failed": {"server": "a", "by": "ended"}, "then": {"states": {"a": "Suspect"}, "check": ["a"], "probe": ["a"]}},
		{"at": 3101, "failed": {"server": "a", "by": "opening"}, "then": {"states": {"a": "Down"}, "check": []}},
		{"at": 3601, "wait": true, "then": {"check": ["a"]}}
	]}`), &own); err != nil {
		t.Fatal(err)
	}
	play(t, &own, DefaultTimers())
}

func play(t *testing.T, trace *trace, timers Timers) {
	options := Options{
		Direct: trace.Options.Direct, OwnWrites: trace.Options.OwnWrites == nil || *trace.Options.OwnWrites,
		TrustsFingerprints: trace.Options.TrustsFingerprints, Timers: timers,
		Wait: func() float64 {
			if trace.Random == nil {
				return 1
			}
			return *trace.Random
		},
	}
	if trace.Options.Group != 0 {
		options.Group = groupID(trace.Options.Group)
	}
	for _, given := range trace.Given {
		options.Addresses = append(options.Addresses, address(given))
	}
	p := &player{T: t, trace: trace, rules: NewRules(options), calls: map[int]*Call{}, numbers: map[string]int64{}, checks: map[*Server]Address{}}
	for i, step := range trace.Steps {
		got := p.step(step)
		for member, want := range step.Then {
			if !reflect.DeepEqual(plain(got[member]), plain(want)) {
				t.Errorf("step %d at %d: %s is %v, want %v", i, step.At, member, plain(got[member]), plain(want))
			}
		}
	}
}

// plain is a value as JSON holds it, so that numbers and names compare whatever their Go types are.
func plain(v any) any {
	data, err := json.Marshal(v)
	if err != nil {
		panic(err)
	}
	var out any
	if err := json.Unmarshal(data, &out); err != nil {
		panic(err)
	}
	return out
}

// at is the server that the client reaches at an address.
func (p *player) at(at Address) *Server {
	if place := p.rules.placeAt(at); place != nil {
		return place.server
	}
	for _, s := range p.rules.servers {
		if s.told != nil && s.told.Same(at) {
			return s
		}
	}
	for _, s := range p.rules.servers {
		if s.at.Same(at) {
			return s
		}
	}
	p.Fatalf("the client reaches no server at %v", at)
	return nil
}

func (p *player) named(name string) *Server {
	if s := p.rules.byID(name); s != nil {
		return s
	}
	return p.at(address(name))
}

func (p *player) ask(a *asked) *Call {
	call := &Call{Database: a.Database, Draw: a.Draw}
	if call.Database == "" {
		call.Database = "shop"
	}
	call.Reads = map[string]Reads{"": Writable, "prefer-writable": PreferWritable, "read-only": ReadOnly, "prefer-read-only": PreferReadOnly, "nearest": Nearest}[a.Reads]
	if a.StalenessMs != nil {
		call.Stale, call.StalenessMs = true, *a.StalenessMs
	}
	if a.After != "" {
		position, ok := ParsePosition(a.After)
		if !ok {
			p.Fatalf("%q is no position", a.After)
		}
		call.After = &position
	}
	for _, failed := range a.FailedOn {
		call.FailedOn = append(call.FailedOn, p.named(failed))
	}
	return call
}

func (p *player) report(from *reportStep) *protocol.GroupReport {
	one := 1
	or := func(n *int) int {
		if n == nil {
			n = &one
		}
		return *n
	}
	r := &protocol.GroupReport{
		GroupID: groupID(or(from.Group)), Epoch: from.Epoch, Revision: [16]byte{15: byte(or(from.Revision))}, Reason: from.Reason,
		Self: -1, Writable: -1,
	}
	servers := p.trace.Servers
	if from.Servers != nil {
		servers = *from.Servers
	}
	self := from.From
	if from.Self.given {
		self, _ = from.Self.value.(string)
	}
	writable := from.Writable
	for _, flag := range from.Flags {
		r.Flags |= map[string]protocol.GroupFlags{"writes": protocol.GroupTakesWrites, "reads": protocol.GroupServesCurrentReads,
			"staleReads": protocol.GroupServesStaleReads, "outcomes": protocol.GroupAnswersOutcomes}[flag]
		if flag == "writes" {
			writable = self
		}
	}
	for i, listed := range servers {
		server := protocol.GroupServer{ID: listed.id, Host: address(listed.at).Host, Port: 5150}
		if listed.fingerprint != "" {
			server.HasFingerprint = true
			if _, err := hex.Decode(server.Fingerprint[:], []byte(listed.fingerprint)); err != nil {
				p.Fatal(err)
			}
		}
		r.Servers = append(r.Servers, server)
		if listed.id == self {
			r.Self = i
		}
		if listed.id == writable {
			r.Writable = i
		}
	}
	if self != "" && r.Self < 0 {
		p.Fatalf("the report's servers do not hold %q", self)
	}
	if self == "" {
		self = from.From
	}
	r.Instance = [8]byte{self[0], byte(or(from.Instance))}
	key := string(r.Instance[:])
	p.numbers[key]++
	if from.Number != nil {
		p.numbers[key] = *from.Number
	}
	r.Number = p.numbers[key]
	switch age := from.StalenessMs; {
	case age.given && age.value == nil:
		r.StalenessMs = protocol.StalenessUnknown
	case age.given:
		r.StalenessMs = uint32(age.value.(float64))
	}
	return r
}

// link is the check that runs at an address, or else a connection of the pool.
func (p *player) link(from, over string) Link {
	at := address(from)
	if over == "" {
		for s, checked := range p.checks {
			if s.check != 0 && checked.Same(at) {
				return Link{Server: s, Address: at, Check: s.check}
			}
		}
	}
	return Link{Server: p.at(at), Address: at, Through: over == "through"}
}

var causes = map[string]Cause{"opening": Opening, "ping": Ping, "ended": Ended, "watchEnded": WatchEnded, "credentials": Credentials, "certificate": Certificate, "connectRefused": ConnectRefused,
	"connectBusy": ConnectBusy}

func (p *player) step(step *step) map[string]any {
	r, now := p.rules, ms(step.At)
	var chosen *Call
	got := map[string]any{}
	// What the servers are called goes by what the client knew before the step, for those it forgets.
	switch {
	case step.Start:
		r.Start(now)
	case step.Wait:
		r.Advance(now)
	case step.Close:
		r.Close(now)
	case step.Report != nil:
		p.advance(now)
		report := p.report(step.Report)
		var on Link
		if opened := step.Report.OpenedFor; opened == "" {
			on = p.link(step.Report.From, step.Report.Over)
		} else {
			on = Link{Server: p.named(opened), Address: address(step.Report.From)}
			if step.Report.Over == "" && p.checks[on.Server].Same(on.Address) {
				on.Check = on.Server.check
			}
		}
		r.Report(now, on, report)
	case step.None != nil:
		p.advance(now)
		r.Report(now, p.link(step.None.From, ""), nil)
	case step.Failed != nil:
		p.advance(now)
		p.fail(now, step)
	case step.Pong != nil:
		p.advance(now)
		r.Pong(now, p.named(step.Pong.From), time.Duration(step.Pong.RoundTripMs*float64(time.Millisecond)))
	case step.InUse != nil:
		for name, n := range step.InUse {
			r.InUse(p.named(name), n)
		}
	case step.Choose != nil:
		p.advance(now)
		chosen = p.ask(&step.Choose.asked)
		chosen.GoesOnFrom = p.calls[step.Choose.GoesOnFrom]
		p.calls[step.Choose.Call] = chosen
		r.Choose(now, chosen)
	case step.Left != nil:
		r.Advance(now)
		r.Left(p.calls[step.Left.Call])
	case step.Pause != nil:
		p.advance(now)
		got["pauseMs"] = float64(r.Pause(now, p.ask(&step.Pause.asked), step.Pause.Attempt, step.Pause.Unit)) / float64(time.Millisecond)
	case step.Position != nil:
		database := step.Position.Database
		switch {
		case step.Position.Lost:
			r.WriteLost(now, database)
		default:
			sentAt, value := step.At, int64(protocol.NoPosition)
			if step.Position.SentAt != nil {
				sentAt = *step.Position.SentAt
			}
			if step.Position.Value != nil {
				value = *step.Position.Value
			}
			r.Positioned(now, database, value, step.Position.Current, ms(sentAt))
		}
	default:
		p.Fatalf("the step at %d has no event this player knows", step.At)
	}
	p.observe(step, chosen, got)
	return got
}

// advance acts on the timers first, so that a check they begin is there for the event.
func (p *player) advance(now time.Duration) {
	p.rules.Advance(now)
	p.noteChecks(p.rules.decisions)
}

func (p *player) noteChecks(decisions []Decision) {
	for _, d := range decisions {
		if d.Action == Check {
			p.checks[d.Server] = d.Address
		}
	}
}

func (p *player) fail(now time.Duration, step *step) {
	r, by := p.rules, causes[step.Failed.By]
	if step.Failed.Call != 0 {
		call := p.calls[step.Failed.Call]
		s, at, through := call.Given()
		if s == nil || s != p.named(step.Failed.Server) {
			p.Fatalf("the call at %d was not given %s", step.At, step.Failed.Server)
		}
		r.Failed(now, Link{Server: s, Address: at, Through: through}, by, call)
		return
	}
	s := p.named(step.Failed.Server)
	link := Link{Server: s, Address: s.at}
	switch by {
	case Ping, WatchEnded:
		link.Check = s.watch
	case Opening, Credentials, Certificate, ConnectBusy:
		if s.check != 0 {
			link.Check, link.Address = s.check, p.checks[s]
		}
	}
	r.Failed(now, link, by, nil)
}

// observe works out every member that then may hold.
func (p *player) observe(step *step, chosen *Call, got map[string]any) {
	r := p.rules
	decisions := r.Take()
	p.noteChecks(decisions)
	lists := map[Action]string{Check: "check", SendPing: "ping", Probe: "probe", CloseIdle: "close", CloseThrough: "closeThrough", Forget: "forget"}
	names := map[string][]string{}
	for _, member := range lists {
		names[member] = []string{}
	}
	given := map[string]any{}
	got["changed"] = false
	for _, d := range decisions {
		switch d.Action {
		case Check:
			names["check"] = append(names["check"], nameAt(d.Server, d.Address))
		case Changed:
			got["changed"] = true
		case Give:
			for number, call := range p.calls {
				if call != d.Call {
					continue
				}
				switch {
				case d.End != None:
					given[fmt.Sprint(number)] = map[string]string{"error": d.End.String()}
				case d.Server == nil:
					given[fmt.Sprint(number)] = "wait"
				case d.Through:
					given[fmt.Sprint(number)] = map[string]string{"through": nameAt(d.Server, d.Address)}
				default:
					given[fmt.Sprint(number)] = nameAt(d.Server, d.Address)
				}
			}
		case StopCheck, CloseWatch:
		default:
			names[lists[d.Action]] = append(names[lists[d.Action]], name(d.Server))
		}
	}
	for member, servers := range names {
		slices.Sort(servers)
		got[member] = slices.Compact(servers)
	}
	got["chosen"], got["group"], got["writable"] = given, r.Phase().String(), nil
	if s := r.Writable(); s != nil {
		got["writable"] = name(s)
	}
	if chosen != nil {
		got["bounds"] = nil
		if read, declared := r.Bounds(chosen); declared {
			got["bounds"] = map[string]int64{"maxStalenessMs": int64(read.MaxStalenessMs), "minPosition": read.MinPosition}
		}
	}
	got["states"] = p.each(step, "states", func(s *Server) any { return s.state.String() })
	got["roundTrips"] = p.each(step, "roundTrips", func(s *Server) any {
		if !s.measured {
			return nil
		}
		return float64(s.roundTrip) / float64(time.Millisecond)
	})
	got["trusts"] = p.each(step, "trusts", func(s *Server) any {
		if s.fingerprint == nil {
			return nil
		}
		return strings.ToUpper(hex.EncodeToString(s.fingerprint[:]))
	})
}

func (p *player) each(step *step, member string, of func(*Server) any) map[string]any {
	wanted, _ := step.Then[member].(map[string]any)
	got := map[string]any{}
	for name := range maps.Keys(wanted) {
		got[name] = nil
		for _, s := range p.rules.servers {
			// An address names a server until it has an id.
			if s.ID == name || (s.ID == "" && p.rules.byID(name) == nil && has(s.ring(), address(name))) {
				got[name] = of(s)
			}
		}
	}
	return got
}
