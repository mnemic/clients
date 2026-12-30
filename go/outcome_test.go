// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"context"
	"errors"
	"testing"
	"time"

	mnemic "mnemic.io/go"
	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

// flagsOf are an ExecuteMql's flags and the transaction it names, all zero for none.
func flagsOf(body []byte) (flags byte, tx mnemic.UUID) {
	flags = body[4]
	at := 5
	if flags&0x04 != 0 {
		at += 8
	}
	if flags&0x10 != 0 {
		copy(tx[:], body[at:])
	}
	return flags, tx
}

// begun is the transaction beginOk names.
var begun = mnemic.MustParseUUID("0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13")

func reportUnknown(c *mnemic.Config) { c.ReportUnknownCommitOutcomes = true }

// unknownOutcome requires err to report the unknown outcome of tx's commit, with the class and code an error that says
// so has, and never as retryable or as a cancellation.
func unknownOutcome(t *testing.T, err error, tx mnemic.UUID, class mnemic.ErrorClass, code string) *mnemic.TxOutcomeUnknownError {
	t.Helper()
	var (
		unknown  *mnemic.TxOutcomeUnknownError
		server   *mnemic.Error
		canceled *mnemic.CanceledError
		batch    *mnemic.BatchError
	)
	if !errors.As(err, &unknown) || unknown.TxID != tx {
		t.Fatalf("%T %v does not report the unknown outcome of %s", err, err, tx)
	}
	if !errors.As(err, &server) || server.Class != class || server.Code != code || !errors.Is(err, class) || server.Retryable() {
		t.Fatalf("the unknown outcome is the error %+v", server)
	}
	if errors.As(err, &canceled) || errors.As(err, &batch) {
		t.Fatalf("the unknown outcome is reported as a cancellation or a batch's error: %v", err)
	}
	return unknown
}

// TestStatementsNameTheirTransactionWhenAsked names a fresh transaction for each statement sent on its own, and none for
// one behind an unanswered request, inside a transaction, or for the BEGIN itself; every request asks for its outcome.
func TestStatementsNameTheirTransactionWhenAsked(t *testing.T) {
	s := newFakeServer(t)
	conn, p := s.open(reportUnknown)
	ctx := t.Context()
	first := execAsync(ctx, conn, "INSERT 1")
	one, body := p.expect(protocol.OpExecuteMql)
	flags, firstName := flagsOf(body)
	if flags != 0x18 || firstName == (mnemic.UUID{}) {
		t.Fatalf("the first statement has the flags 0x%02x and names %s", flags, firstName)
	}
	second := execAsync(ctx, conn, "INSERT 2")
	two, body := p.expect(protocol.OpExecuteMql)
	if flags, _ := flagsOf(body); flags != 0x08 {
		t.Fatalf("a statement behind an unanswered one has the flags 0x%02x", flags)
	}
	p.send(kit.MqlOk(one, 0, 1, ""), kit.MqlOk(two, 0, 1, ""))
	await(t, first)
	await(t, second)
	third := execAsync(ctx, conn, "INSERT 3")
	three, body := p.expect(protocol.OpExecuteMql)
	if flags, name := flagsOf(body); flags != 0x18 || name == firstName {
		t.Fatalf("the third statement has the flags 0x%02x and names %s", flags, name)
	}
	p.send(kit.MqlOk(three, 0, 1, ""))
	await(t, third)
	done := make(chan error, 1)
	go func() {
		done <- conn.RunTx(ctx, fastRetry, func(tx *mnemic.Tx) error { _, err := tx.Exec(ctx, "INSERT 4"); return err })
	}()
	for _, answer := range []func(uint32) []byte{
		beginOk,
		func(id uint32) []byte { return kit.MqlOk(id, protocol.SessionTransaction, 1, "") },
		func(id uint32) []byte { return kit.MqlOk(id, 0, -1, "") },
	} {
		id, body := p.expect(protocol.OpExecuteMql)
		if flags, _ := flagsOf(body); flags != 0x08 {
			t.Fatalf("a statement of a transaction has the flags 0x%02x", flags)
		}
		p.send(answer(id))
	}
	if err := <-done; err != nil {
		t.Fatal(err)
	}
}

// TestStatementsSetNoFlagUnlessAsked keeps every request as a 1.0 server reads it.
func TestStatementsSetNoFlagUnlessAsked(t *testing.T) {
	s := newFakeServer(t)
	conn, p := s.open(nil)
	done := execAsync(t.Context(), conn, "INSERT")
	id, body := p.expect(protocol.OpExecuteMql)
	if flags, _ := flagsOf(body); flags != 0 {
		t.Fatalf("the statement has the flags 0x%02x", flags)
	}
	_ = p.nc.Close()
	a := await(t, done)
	if ce := new(mnemic.ConnectionError); !errors.As(a.err, &ce) || errors.As(a.err, new(*mnemic.TxOutcomeUnknownError)) {
		t.Fatalf("request %d failed with %v", id, a.err)
	}
}

// TestAWriteNeverAnsweredNamesItsTransaction reports a statement written and never answered as unknown when asked, named
// by the transaction its request named, with the connection's failure as its cause and for telemetry.
func TestAWriteNeverAnsweredNamesItsTransaction(t *testing.T) {
	s := newFakeServer(t)
	conn, p := s.open(reportUnknown)
	done := execAsync(t.Context(), conn, "INSERT")
	_, body := p.expect(protocol.OpExecuteMql)
	_, name := flagsOf(body)
	_ = p.nc.Close()
	a := await(t, done)
	unknown := unknownOutcome(t, a.err, name, mnemic.ClassCancellation, "COMMIT_OUTCOME_UNKNOWN")
	var ce *mnemic.ConnectionError
	if !errors.As(unknown.Cause, &ce) || !errors.As(a.err, &ce) {
		t.Fatalf("its cause is %v", unknown.Cause)
	}
	if errorType, code := mnemic.ErrorType(a.err); errorType != "ConnectionFailed" || code != "" {
		t.Fatalf("telemetry names it %q %q", errorType, code)
	}
}

// TestACancelledWriteNeverAnsweredIsUnknown reports the statement's outcome and not the cancellation, which would say
// that nothing took effect.
func TestACancelledWriteNeverAnsweredIsUnknown(t *testing.T) {
	s := newFakeServer(t)
	conn, p := s.open(func(c *mnemic.Config) { reportUnknown(c); c.CancelGrace = 100 * time.Millisecond })
	ctx, cancel := context.WithCancel(t.Context())
	done := execAsync(ctx, conn, "INSERT")
	_, body := p.expect(protocol.OpExecuteMql)
	_, name := flagsOf(body)
	cancel()
	p.expect(protocol.OpCancelRequest)
	unknownOutcome(t, await(t, done).err, name, mnemic.ClassCancellation, "COMMIT_OUTCOME_UNKNOWN")
}

// TestTheEndOfTheSession reports the notice, which fails only requests that never ran, as it is, and rows cut short as an
// unknown outcome, however many of them the application was handed.
func TestTheEndOfTheSession(t *testing.T) {
	s := newFakeServer(t)
	conn, p := s.open(reportUnknown)
	done := execAsync(t.Context(), conn, "INSERT")
	p.expect(protocol.OpExecuteMql)
	p.send(kit.SessionEnded("MAINTENANCE"))
	var ended *mnemic.Error
	if a := await(t, done); !errors.As(a.err, &ended) || ended.Code != "SESSION_ENDED" || errors.As(a.err, new(*mnemic.TxOutcomeUnknownError)) {
		t.Fatalf("a statement the notice failed: %v", a.err)
	}
	conn, p = s.open(reportUnknown)
	go func() {
		id, _ := p.expect(protocol.OpExecuteMql)
		p.send(kit.ResultSchema(id, kit.IDSchema), kit.IDRow(id, 1))
		_ = p.nc.Close()
	}()
	rows, err := conn.Query(t.Context(), "FROM [A].[B]")
	if err != nil {
		t.Fatal(err)
	}
	n := 0
	for rows.Next() {
		n++
	}
	unknown := new(mnemic.TxOutcomeUnknownError)
	if n != 1 || !errors.As(rows.Err(), &unknown) || unknown.TxID == (mnemic.UUID{}) || !errors.As(rows.Err(), new(*mnemic.ConnectionError)) {
		t.Fatalf("rows cut short after %d: %v", n, rows.Err())
	}
}

// TestAnErrorThatLeavesACommitInDoubtIsUnknown reports an error the server marked as unknown always, a cancelled
// statement's too, whatever its class.
func TestAnErrorThatLeavesACommitInDoubtIsUnknown(t *testing.T) {
	for _, cancelled := range []bool{false, true} {
		s := newFakeServer(t)
		conn, p := s.open(nil)
		ctx, cancel := context.WithCancel(t.Context())
		defer cancel()
		done := make(chan error, 1)
		go func() {
			_, err := conn.Exec(ctx, "INSERT", mnemic.RequestOptions{ReportCommitOutcome: true})
			done <- err
		}()
		id, _ := p.expect(protocol.OpExecuteMql)
		class, code := mnemic.ClassTransient, "WAL_FLUSH_FAILED"
		if cancelled {
			class, code = mnemic.ClassCancellation, "COMMIT_OUTCOME_UNKNOWN"
			cancel()
			p.expect(protocol.OpCancelRequest)
		}
		p.send(kit.WithOutcome(kit.Error(id, 0, class, code, "In doubt."), &begun))
		err := <-done
		if unknown := unknownOutcome(t, err, begun, class, code); unknown.Cause != nil {
			t.Fatalf("an answered error has the cause %v", unknown.Cause)
		}
		if errorType, status := mnemic.ErrorType(err); errorType != class.String()+"/"+code || status != code {
			t.Fatalf("telemetry names it %q %q", errorType, status)
		}
	}
}

// commits are the ways a client sends a COMMIT of a transaction it began.
var commits = map[string]func(context.Context, *mnemic.Conn) error{
	"Commit": func(ctx context.Context, conn *mnemic.Conn) error {
		tx, err := conn.Begin(ctx, mnemic.IsolationDefault)
		if err != nil {
			return err
		}
		return tx.Commit(ctx)
	},
	"RunTx": func(ctx context.Context, conn *mnemic.Conn) error {
		runs := 0
		return conn.RunTx(ctx, fastRetry, func(*mnemic.Tx) error {
			if runs++; runs > 1 {
				return errors.New("the work ran again")
			}
			return nil
		})
	},
	"Batch": func(ctx context.Context, conn *mnemic.Conn) error {
		_, err := conn.Batch(ctx, []mnemic.BatchStatement{{MQL: "INSERT"}}, mnemic.BatchOptions{})
		return err
	},
}

// commitOn runs send on a new connection to the COMMIT, which answer answers, and returns what send returned.
func commitOn(t *testing.T, send func(context.Context, *mnemic.Conn) error, mutate func(*mnemic.Config), answer func(p *peer, id uint32)) error {
	t.Helper()
	conn, p := newFakeServer(t).open(mutate)
	done := make(chan error, 1)
	go func() { done <- send(t.Context(), conn) }()
	id, _ := p.expect(protocol.OpExecuteMql)
	p.send(beginOk(id))
	id, body := p.expect(protocol.OpExecuteMql)
	if string(body[len(body)-8:len(body)-2]) == "INSERT" {
		p.send(kit.MqlOk(id, protocol.SessionTransaction, 1, ""))
		id, _ = p.expect(protocol.OpExecuteMql)
	}
	answer(p, id)
	select {
	case err := <-done:
		return err
	case <-time.After(5 * time.Second):
		t.Fatal("the COMMIT was never settled")
		return nil
	}
}

// TestACommitWhoseOutcomeIsUnknown reports a COMMIT answered COMMIT_OUTCOME_UNKNOWN as unknown always, named by the
// transaction its BEGIN returned, and one never answered only when asked.
func TestACommitWhoseOutcomeIsUnknown(t *testing.T) {
	inDoubt := func(p *peer, id uint32) {
		p.send(kit.Error(id, 0, protocol.ClassCancellation, "COMMIT_OUTCOME_UNKNOWN", "The commit's outcome is not known."))
	}
	silent := func(p *peer, _ uint32) { _ = p.nc.Close() }
	for name, send := range commits {
		t.Run(name, func(t *testing.T) {
			unknownOutcome(t, commitOn(t, send, nil, inDoubt), begun, mnemic.ClassCancellation, "COMMIT_OUTCOME_UNKNOWN")
			unknown := unknownOutcome(t, commitOn(t, send, reportUnknown, silent), begun, mnemic.ClassCancellation, "COMMIT_OUTCOME_UNKNOWN")
			if ce := new(mnemic.ConnectionError); !errors.As(unknown.Cause, &ce) {
				t.Fatalf("its cause is %v", unknown.Cause)
			}
			err := commitOn(t, send, nil, silent)
			if ce := new(mnemic.ConnectionError); !errors.As(err, &ce) || ce.Outcome != mnemic.OutcomeUnknown || errors.As(err, new(*mnemic.TxOutcomeUnknownError)) {
				t.Fatalf("without asking, a COMMIT never answered failed with %v", err)
			}
		})
	}
}

// TestACommitByHandNamesTheTransactionItWasSentInto names the one a statement of the application's began last, and none
// once one of them ended the transaction and no other began.
func TestACommitByHandNamesTheTransactionItWasSentInto(t *testing.T) {
	second := mnemic.MustParseUUID("0193f2a1-7b5c-7d11-8e2a-91b7c4d05f14")
	for name, c := range map[string]struct {
		statements []string
		tx         *mnemic.UUID
	}{
		"nothing of its own":           {[]string{"INSERT"}, &begun},
		"a COMMIT and a BEGIN":         {[]string{"INSERT", "COMMIT", "BEGIN TRANSACTION", "INSERT"}, &second},
		"a ROLLBACK and a BEGIN":       {[]string{"ROLLBACK", "BEGIN TRANSACTION"}, &second},
		"a COMMIT, and nothing behind": {[]string{"INSERT", "COMMIT"}, nil},
	} {
		t.Run(name, func(t *testing.T) {
			err := commitOn(t, func(ctx context.Context, conn *mnemic.Conn) error {
				tx, err := conn.Begin(ctx, mnemic.IsolationDefault)
				if err != nil {
					return err
				}
				for _, mql := range c.statements {
					if _, err := tx.Exec(ctx, mql); err != nil {
						return err
					}
				}
				return tx.Commit(ctx)
			}, reportUnknown, func(p *peer, id uint32) {
				// commitOn answered an INSERT at the start.
				rest := c.statements[1:]
				if c.statements[0] != "INSERT" {
					rest = c.statements
				}
				for _, mql := range rest {
					switch mql {
					case "BEGIN TRANSACTION":
						answer := beginOk(id)
						answer[len(answer)-2] = second[15]
						p.send(answer)
					case "INSERT":
						p.send(kit.MqlOk(id, protocol.SessionTransaction, 1, ""))
					default:
						p.send(kit.MqlOk(id, 0, -1, ""))
					}
					id, _ = p.expect(protocol.OpExecuteMql)
				}
				_ = p.nc.Close()
			})
			if c.tx != nil {
				unknownOutcome(t, err, *c.tx, mnemic.ClassCancellation, "COMMIT_OUTCOME_UNKNOWN")
			} else if !errors.As(err, new(*mnemic.ConnectionError)) || errors.As(err, new(*mnemic.TxOutcomeUnknownError)) {
				t.Fatalf("a COMMIT sent into no transaction failed with %T %v", err, err)
			}
		})
	}
}

// TestATransactionWhoseBeginWasNeverAnsweredRunsAgain runs it on another connection, since a BEGIN commits nothing and
// names nothing.
func TestATransactionWhoseBeginWasNeverAnsweredRunsAgain(t *testing.T) {
	s := newFakeServer(t)
	cfg := &mnemic.PoolConfig{Config: *s.config()}
	reportUnknown(&cfg.Config)
	pool, err := mnemic.NewPoolConfig(cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer pool.Close()
	done := make(chan error, 1)
	go func() { done <- pool.RunTx(t.Context(), fastRetry, func(*mnemic.Tx) error { return nil }) }()
	for attempt := range 2 {
		p := s.accept()
		id, _ := p.expect(protocol.OpConnect)
		p.send(kit.ConnectOk(id, 1, "1.1.0"))
		id, _ = p.expect(protocol.OpExecuteMql)
		if attempt == 0 {
			_ = p.nc.Close()
			continue
		}
		p.send(beginOk(id))
		id, _ = p.expect(protocol.OpExecuteMql)
		p.send(kit.MqlOk(id, 0, -1, ""))
		id, _ = p.expect(protocol.OpResetSession)
		p.send(kit.ResetOk(id, 1))
	}
	if err := <-done; err != nil {
		t.Fatal(err)
	}
}
