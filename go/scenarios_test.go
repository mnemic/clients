// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"bufio"
	"context"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"sync"
	"testing"
	"time"

	"mnemic.io/go"
)

// The repository's scenarios, scenarios/, whose server.json says how to read them, played to the pool.

type scenarioServer struct {
	Frames map[string]string
	Server map[string]json.RawMessage
}

type scenarioStep struct {
	Execute, Query, Call         string
	Timeout, Leave, Catch, Pause bool
}

type scenario struct {
	Name        string
	URL         string
	Options     struct{ ReportUnknownCommitOutcomes bool }
	Connections []map[string]json.RawMessage
	Run         struct {
		scenarioStep
		Transaction []scenarioStep
		Batch       []string
	}
	Then struct {
		Outcome     string
		Transaction string
		Runs        *int
		Received    [][]string
	}
}

const (
	scenarioTimeout = 300 * time.Millisecond
	scenarioBound   = 10 * time.Second
)

func readScenarios(t *testing.T, name string, into any) {
	t.Helper()
	data, err := os.ReadFile(filepath.Join("..", "scenarios", name))
	if err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal(data, into); err != nil {
		t.Fatal(err)
	}
}

// scriptedServer plays one scenario's server.
type scriptedServer struct {
	script   *scenarioServer
	played   *scenario
	listener net.Listener
	ended    chan struct{}
	endOnce  sync.Once
	mu       sync.Mutex
	received [][]string
	answered map[string]int
}

func (s *scriptedServer) accept() {
	for {
		conn, err := s.listener.Accept()
		if err != nil {
			return
		}
		s.mu.Lock()
		index := len(s.received)
		s.received = append(s.received, []string{})
		s.mu.Unlock()
		go s.serve(conn, index)
	}
}

func (s *scriptedServer) entry(index int, key string) (json.RawMessage, bool) {
	if index < len(s.played.Connections) {
		if entry, ok := s.played.Connections[index][key]; ok {
			return entry, true
		}
	}
	entry, ok := s.script.Server[key]
	return entry, ok
}

// actions is what the server sends for key: one answer, or the next of several.
func (s *scriptedServer) actions(index int, key string) []string {
	entry, _ := s.entry(index, key)
	var one []string
	if entry == nil || json.Unmarshal(entry, &one) == nil {
		return one
	}
	var each [][]string
	if err := json.Unmarshal(entry, &each); err != nil {
		panic(err)
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	s.answered[key]++
	return each[min(s.answered[key], len(each))-1]
}

func (s *scriptedServer) serve(conn net.Conn, index int) {
	defer conn.Close()
	receive := func(what string) {
		s.mu.Lock()
		s.received[index] = append(s.received[index], what)
		s.mu.Unlock()
	}
	connects := strings.HasPrefix(s.played.Then.Received[0][0], "Connect")
	unanswered := map[uint32]string{}
	// request is one that was read: its identifier, and the text its answer stands under.
	type request struct {
		id  uint32
		key string
	}
	stream := bufio.NewReader(conn)
	next := func() (request, error) {
		head := make([]byte, 4)
		if _, err := io.ReadFull(stream, head); err != nil {
			return request{}, err
		}
		data := make([]byte, binary.LittleEndian.Uint32(head))
		if _, err := io.ReadFull(stream, data); err != nil {
			return request{}, err
		}
		opcode, body := data[0], data[1:]
		id := binary.LittleEndian.Uint32(body)
		var key string
		switch opcode {
		case 0x70:
			_, _ = conn.Write(append(append(head, 0x71), body...))
			return request{}, nil
		case 0x60, 0x63:
			key = map[byte]string{0x60: "Connect", 0x63: "ConnectWithSessionParameters"}[opcode]
			if connects {
				receive(key)
			}
		case 0x61:
			key = "ResetSession"
		case 0x62:
			receive("(cancel)")
			key = "(cancel) " + unanswered[id]
			delete(unanswered, id)
		default:
			at := 5
			if body[4]&0x04 != 0 {
				at += 8
			}
			if body[4]&0x10 != 0 {
				at += 16
			}
			key = string(body[at+4 : at+4+int(binary.LittleEndian.Uint32(body[at:]))])
			if _, ok := s.entry(index, key); !ok {
				key, _, _ = strings.Cut(key, " ")
			}
			receive(key)
		}
		return request{id, key}, nil
	}
	// read is what arrived during a wait and is not answered yet.
	var read []request
	for {
		var asked request
		if len(read) > 0 {
			asked, read = read[0], read[1:]
		} else {
			var err error
			if asked, err = next(); err != nil {
				return
			}
		}
		id, key := asked.id, asked.key
		if key == "" {
			continue
		}
		actions := s.actions(index, key)
		if len(actions) > 0 && actions[0] == "(wait)" {
			for {
				_ = conn.SetReadDeadline(time.Now().Add(100 * time.Millisecond))
				_, err := stream.Peek(1)
				_ = conn.SetReadDeadline(time.Time{})
				if err != nil {
					break
				}
				early, err := next()
				if err != nil {
					break
				}
				read = append(read, early)
			}
			receive("(answer)")
			actions = actions[1:]
		}
		if len(actions) == 0 || actions[len(actions)-1] == "row" {
			unanswered[id] = key
		}
		for _, action := range actions {
			if action == "(close)" {
				_ = conn.Close()
				s.endOnce.Do(func() { close(s.ended) })
				return
			}
			frame, err := hex.DecodeString(s.script.Frames[action])
			if err != nil {
				panic(err)
			}
			if frame[4] >= 0x80 {
				binary.LittleEndian.PutUint32(frame[5:], id)
			}
			_, _ = conn.Write(frame)
		}
	}
}

// scenarioOutcome is what an error reports, in the script's words.
func scenarioOutcome(err error) string {
	var (
		unknown    *mnemic.TxOutcomeUnknownError
		canceled   *mnemic.CanceledError
		server     *mnemic.Error
		connection *mnemic.ConnectionError
		fault      *mnemic.ProtocolError
		batch      *mnemic.BatchError
	)
	kind := ""
	switch {
	case err == nil:
		return "success"
	case errors.As(err, &unknown):
		return "unknown"
	case errors.As(err, &canceled):
		return "cancellation"
	case errors.As(err, &server):
		return server.Class.String() + "/" + server.Code
	case errors.As(err, &batch):
		return "a batch's error: " + err.Error()
	case errors.As(err, &fault):
		kind = "fault"
	case errors.As(err, &connection):
		kind = "connection"
	default:
		return err.Error()
	}
	if strings.Contains(err.Error(), "outcome of the commit is unknown") && strings.Contains(err.Error(), "apply it twice") {
		kind += ", may have committed"
	}
	return kind
}

// playedOutcome is what an error reports, held against what the scenario wants: a batch's error is told from the failure it
// holds only where the scenario asks.
func playedOutcome(err error, wanted string) string {
	var batch *mnemic.BatchError
	switch {
	case wanted == "any failure" && err != nil:
		return wanted
	case strings.HasPrefix(wanted, "stopped at ") && errors.As(err, &batch):
		if len(batch.Results) != max(batch.Index, 0) {
			return fmt.Sprintf("stopped at %d with %d answers", batch.Index, len(batch.Results))
		}
		return fmt.Sprintf("stopped at %d, %s", batch.Index, scenarioOutcome(batch.Err))
	}
	return scenarioOutcome(err)
}

// playedTransaction is the transaction an unknown outcome names, or empty.
func playedTransaction(err error) string {
	var unknown *mnemic.TxOutcomeUnknownError
	if !errors.As(err, &unknown) {
		return ""
	}
	return unknown.TxID.String()
}

// scenarioTarget is what a step runs on: a transaction, or the pool.
type scenarioTarget interface {
	Exec(ctx context.Context, mql string, args ...any) (mnemic.Result, error)
	Query(ctx context.Context, mql string, args ...any) (*mnemic.Rows, error)
}

func (s *scriptedServer) step(target scenarioTarget, step scenarioStep) error {
	ctx, cancel := context.WithCancel(context.Background())
	if step.Timeout {
		ctx, cancel = context.WithTimeout(context.Background(), scenarioTimeout)
	}
	defer cancel()
	switch {
	case step.Pause:
		select {
		case <-s.ended:
			time.Sleep(100 * time.Millisecond)
			return nil
		case <-time.After(scenarioBound):
			return errors.New("the server did not end the connection")
		}
	case step.Call == "commit":
		return target.(*mnemic.Tx).Commit(ctx)
	case step.Call == "rollback":
		return target.(*mnemic.Tx).Rollback(ctx)
	case step.Query != "":
		rows, err := target.Query(ctx, step.Query)
		if err != nil {
			return err
		}
		for rows.Next() {
			if step.Leave {
				break
			}
		}
		if err := rows.Close(); err != nil && !step.Leave {
			return err
		}
		if step.Leave {
			return nil
		}
		return rows.Err()
	}
	if _, err := target.Exec(ctx, step.Execute); err != nil && !step.Catch {
		return err
	}
	return nil
}

func (s *scriptedServer) play(t *testing.T) (runs int, err error) {
	url := fmt.Sprintf("tcp://app:secret@%s/Shop", s.listener.Addr())
	if s.played.URL != "" {
		url += "?" + s.played.URL
	}
	cfg, err := mnemic.ParsePoolConfig(url)
	if err != nil {
		t.Fatal(err)
	}
	cfg.CancelGrace = time.Second
	cfg.ReportUnknownCommitOutcomes = s.played.Options.ReportUnknownCommitOutcomes
	ctx, cancel := context.WithTimeout(context.Background(), scenarioBound)
	defer cancel()
	pool, err := mnemic.NewPoolConfig(cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer pool.Close()
	run := s.played.Run
	switch {
	case run.Transaction != nil:
		retry := mnemic.TxOptions{Retry: mnemic.RetryPolicy{MaxAttempts: 3, InitialDelay: time.Nanosecond}}
		err = pool.RunTx(ctx, retry, func(tx *mnemic.Tx) error {
			runs++
			for _, step := range run.Transaction {
				if err := s.step(tx, step); err != nil {
					return err
				}
			}
			return nil
		})
	case run.Batch != nil:
		var statements []mnemic.BatchStatement
		for _, mql := range run.Batch {
			statements = append(statements, mnemic.BatchStatement{MQL: mql})
		}
		if run.Timeout {
			ctx, cancel = context.WithTimeout(ctx, scenarioTimeout)
			defer cancel()
		}
		_, err = pool.Batch(ctx, statements, mnemic.BatchOptions{})
	default:
		err = s.step(pool, run.scenarioStep)
	}
	return runs, err
}

func TestScenarios(t *testing.T) {
	var script scenarioServer
	readScenarios(t, "server.json", &script)
	files, err := filepath.Glob(filepath.Join("..", "scenarios", "*.json"))
	if err != nil || len(files) < 2 {
		t.Fatal(files, err)
	}
	for _, name := range files {
		var file struct{ Scenarios []*scenario }
		readScenarios(t, filepath.Base(name), &file)
		for _, played := range file.Scenarios {
			t.Run(played.Name, func(t *testing.T) {
				t.Parallel()
				listener, err := net.Listen("tcp", "127.0.0.1:0")
				if err != nil {
					t.Fatal(err)
				}
				defer listener.Close()
				server := &scriptedServer{script: &script, played: played, listener: listener, ended: make(chan struct{}), answered: map[string]int{}}
				go server.accept()
				runs, err := server.play(t)
				outcome := playedOutcome(err, played.Then.Outcome)
				if want := played.Then.Transaction; want != "" && playedTransaction(err) != want {
					t.Errorf("%v names the transaction %q, want %s", err, playedTransaction(err), want)
				}
				server.mu.Lock()
				defer server.mu.Unlock()
				if outcome != played.Then.Outcome || !reflect.DeepEqual(server.received, played.Then.Received) || (played.Then.Runs != nil && runs != *played.Then.Runs) {
					t.Errorf("reported %q (%v) after %d runs, the server received %q; want %+v", outcome, err, runs, server.received, played.Then)
				}
			})
		}
	}
}

// A program's own retry loop asks the server's error whether to run again, and a statement its caller cancelled never
// says yes, whatever stopped it.
func TestTheErrorThatStoppedACancelledStatementIsNotRetryable(t *testing.T) {
	var script scenarioServer
	readScenarios(t, "server.json", &script)
	for _, answer := range []string{`"Transient/STATEMENT_DRAINED"`, `"Transient/SESSION_ENDED"`, `"SessionEnded", "(close)"`} {
		played := &scenario{Connections: []map[string]json.RawMessage{{"(cancel) SLOW": json.RawMessage("[" + answer + "]")}}}
		played.Run.Execute, played.Run.Timeout = "SLOW", true
		played.Then.Received = [][]string{{"SLOW"}}
		listener, err := net.Listen("tcp", "127.0.0.1:0")
		if err != nil {
			t.Fatal(err)
		}
		defer listener.Close()
		server := &scriptedServer{script: &script, played: played, listener: listener, ended: make(chan struct{}), answered: map[string]int{}}
		go server.accept()
		_, err = server.play(t)
		var stopped *mnemic.Error
		if !errors.As(err, new(*mnemic.CanceledError)) || !errors.As(err, &stopped) {
			t.Fatalf("%s: %v", answer, err)
		}
		if stopped.Retryable() || !stopped.Class.Retryable() {
			t.Errorf("%s: %v says retryable %v of a class that is %v", answer, stopped, stopped.Retryable(), stopped.Class.Retryable())
		}
	}
}
