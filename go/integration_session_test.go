// SPDX-License-Identifier: Apache-2.0

//go:build integration

package mnemic_test

import (
	"errors"
	"slices"
	"testing"

	mnemic "mnemic.io/go"
)

// shown is the value and the source SHOW reports of slow_query_threshold.
func shown(t *testing.T, query func() (*mnemic.Rows, error)) string {
	t.Helper()
	rows, err := query()
	if err != nil {
		t.Fatal(err)
	}
	text := ""
	for row, err := range rows.All() {
		if err != nil {
			t.Fatal(err)
		}
		value, _ := row.Get("Value")
		source, _ := row.Get("Source")
		text += value.(string) + " " + source.(string)
	}
	return text
}

// TestSessionParametersOnline starts a session with the values its connect gives, which SET overrides and the reset of a
// pooled connection returns to, skips an optional one the server cannot take and fails the connect on a required one.
func TestSessionParametersOnline(t *testing.T) {
	name, pool := itemsDatabase(t, func(c *mnemic.PoolConfig) {
		c.MaxConnections = 1
		c.SessionParameters = []mnemic.SessionParameter{
			{Name: "slow_query_threshold", Value: "250ms"}, {Name: "kit.unknown", Value: "x", Optional: true},
		}
	})
	ctx := ctxFor(t)
	for range 2 {
		lease, err := pool.Acquire(ctx)
		if err != nil {
			t.Fatal(err)
		}
		show := func() (*mnemic.Rows, error) { return lease.Query(ctx, "SHOW slow_query_threshold") }
		if got := shown(t, show); got != "250ms connect" {
			t.Fatalf("the session starts with %q", got)
		}
		if _, err := lease.Exec(ctx, "SET slow_query_threshold = '1s'"); err != nil {
			t.Fatal(err)
		}
		if got := shown(t, show); got == "250ms connect" {
			t.Fatal("SET changed nothing")
		}
		lease.Release()
	}
	for _, c := range []struct {
		parameter mnemic.SessionParameter
		code      string
	}{
		{mnemic.SessionParameter{Name: "kit.unknown", Value: "x"}, "UNKNOWN_OBJECT"},
		{mnemic.SessionParameter{Name: "slow_query_threshold", Value: "soon"}, "INVALID_VALUE"},
	} {
		cfg := configFor(t, serverURL, name)
		cfg.SessionParameters = []mnemic.SessionParameter{c.parameter}
		_, err := mnemic.ConnectConfig(ctx, cfg)
		var refused *mnemic.Error
		if !errors.As(err, &refused) || refused.Code != c.code {
			t.Errorf("the required %s=%s: %v, want %s", c.parameter.Name, c.parameter.Value, err, c.code)
		}
	}
}

// TestUnknownOutcomesAndAnswersOnline runs every kind of work with ReportUnknownCommitOutcomes set, whose flags the
// server takes on each statement, and is told of each answer with no values, since the server runs no plugin that sets
// any.
func TestUnknownOutcomesAndAnswersOnline(t *testing.T) {
	name, _ := itemsDatabase(t, nil)
	var seen answers
	cfg := configFor(t, serverURL, name)
	cfg.ReportUnknownCommitOutcomes = true
	cfg.StatementAnswered = seen.record
	conn := connect(t, cfg)
	ctx := ctxFor(t)
	const insert = "INSERT INTO [App].[Items] ([Id]: @id, [N]: 0)"
	exec(t, conn, insert, mnemic.Named("id", 101))
	if err := conn.RunTx(ctx, mnemic.TxOptions{}, func(tx *mnemic.Tx) error {
		_, err := tx.Exec(ctx, insert, mnemic.Named("id", 102))
		return err
	}); err != nil {
		t.Fatal(err)
	}
	if _, err := conn.Batch(ctx, []mnemic.BatchStatement{{MQL: insert, Args: []any{mnemic.Named("id", 103)}}}, mnemic.BatchOptions{}); err != nil {
		t.Fatal(err)
	}
	_, err := conn.Exec(ctx, insert, mnemic.Named("id", 101))
	var duplicate *mnemic.Error
	if !errors.As(err, &duplicate) || duplicate.Code != "UNIQUE_VIOLATION" || errors.As(err, new(*mnemic.TxOutcomeUnknownError)) {
		t.Fatalf("a duplicate key: %v", err)
	}
	want := []string{insert + " true", "BEGIN TRANSACTION true", insert + " true", "COMMIT true", "BEGIN TRANSACTION true", insert + " true", "COMMIT true", insert + " false"}
	if got := seen.all(); !slices.Equal(got, want) {
		t.Fatalf("the application was told of\n%q, want\n%q", got, want)
	}
}

// TestThePoolNeverLeasesAnEndedConnectionOnline reopens the database under an idle pooled connection, whose session the
// server ends: a transaction function runs on another connection, at most twice, and the ended one is closed.
func TestThePoolNeverLeasesAnEndedConnectionOnline(t *testing.T) {
	name, pool := itemsDatabase(t, nil)
	ctx := ctxFor(t)
	lease, err := pool.Acquire(ctx)
	if err != nil {
		t.Fatal(err)
	}
	idle := mnemic.LeasedConn(lease)
	if _, err := lease.Exec(ctx, "FROM [App].[Items]"); err != nil {
		t.Fatal(err)
	}
	lease.Release()
	exec(t, connect(t, configFor(t, serverURL, "")), "REOPEN DATABASE ["+name+"]")
	runs, onEnded := 0, false
	err = pool.RunTx(ctx, mnemic.TxOptions{}, func(tx *mnemic.Tx) error {
		runs++
		onEnded = onEnded || mnemic.TxConn(tx) == idle
		_, err := tx.Exec(ctx, "INSERT INTO [App].[Items] ([Id]: 201, [N]: 0)")
		return err
	})
	if err != nil || runs > 2 || (onEnded && runs == 1) {
		t.Fatalf("%d runs, on the ended connection %t: %v", runs, onEnded, err)
	}
	select {
	case <-idle.Done():
	default:
		t.Fatal("the ended connection is still open")
	}
	if ended := idle.Err(); !errors.Is(ended, mnemic.ClassCancellation) {
		t.Fatalf("the connection ended with %v", ended)
	}
}
