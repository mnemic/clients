// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"context"
	"errors"
	"fmt"
	"iter"
	"runtime"
	"slices"

	"mnemic.io/go/protocol"
)

// NamedArg is a statement's parameter: its name without the @, and its value, which binds by its Go type (see
// protocol.AppendValue for the rules).
type NamedArg = protocol.Parameter

// Named is the parameter @name of value.
func Named(name string, value any) NamedArg {
	return NamedArg{Name: name, Value: value}
}

// NamedArgs binds a map of parameters, by name without the @. They are sent in the order of their names, so the same
// map writes the same bytes.
type NamedArgs map[string]any

// RequestOptions say how a statement is answered: its total count, its read sources, which page of it and what its
// failure says of a commit, and which transaction it commits in. Passed among a statement's arguments, they never
// change what it computes.
type RequestOptions = protocol.RequestOptions

// Page asks for one page of a statement's result.
type Page = protocol.Page

// compile is the ExecuteMql of a statement's text and arguments: NamedArg and NamedArgs values bind parameters, and
// RequestOptions set the delivery options. Any other argument is refused, since MQL names every parameter.
func compile(mql string, args []any) (protocol.ExecuteMql, error) {
	req := protocol.ExecuteMql{MQL: mql}
	options := false
	for i, arg := range args {
		switch a := arg.(type) {
		case NamedArg:
			req.Params = append(req.Params, a)
		case *NamedArg:
			req.Params = append(req.Params, *a)
		case NamedArgs:
			for _, name := range slices.Sorted(mapKeys(a)) {
				req.Params = append(req.Params, NamedArg{Name: name, Value: a[name]})
			}
		case RequestOptions:
			if options {
				return req, errors.New("mnemic: a statement takes one RequestOptions")
			}
			options = true
			req.Options = a
		case *RequestOptions:
			if options {
				return req, errors.New("mnemic: a statement takes one RequestOptions")
			}
			options = true
			if a != nil {
				req.Options = *a
			}
		default:
			return req, fmt.Errorf("mnemic: argument %d is %s; a statement's values are named parameters, passed as mnemic.Named(\"name\", value) or mnemic.NamedArgs, and @name in its text", i, describeGoValue(arg))
		}
	}
	return req, nil
}

func mapKeys(m NamedArgs) iter.Seq[string] {
	return func(yield func(string) bool) {
		for k := range m {
			if !yield(k) {
				return
			}
		}
	}
}

// submitOptions say how a request's answer is handled: discard drops its rows as they arrive, traced measures it as
// an operation of its own, and subscribe makes the subscription its MqlOk names; via is the lease the request is made
// through, which refuses it unsent once it no longer holds the connection (Conn.admitLocked), nil for none; inTx marks a
// transaction's own statements, its BEGIN, COMMIT and ROLLBACK among them, which name no transaction to commit in.
type submitOptions struct {
	discard   bool
	traced    bool
	subscribe bool
	inTx      bool
	via       *Lease
}

// submit sends a statement and registers its answer.
func (c *Conn) submit(ctx context.Context, mql string, args []any, opts submitOptions) (*request, error) {
	var measured func(error)
	if opts.traced {
		measured = c.cfg.startOperation(ctx, c.cfg.operation(operationName(mql), mql))
	}
	req, err := compile(mql, args)
	if err != nil {
		err = refused(err)
		if measured != nil {
			measured(err)
		}
		return nil, err
	}
	return c.submitCompiled(ctx, req, opts, measured)
}

func (c *Conn) submitCompiled(ctx context.Context, req protocol.ExecuteMql, opts submitOptions, measured func(error)) (*request, error) {
	if err := ctx.Err(); err != nil {
		err = &CanceledError{Cause: context.Cause(ctx), Outcome: OutcomeNotSent}
		if measured != nil {
			measured(err)
		}
		return nil, err
	}
	c.mu.Lock()
	if err := c.admitLocked(opts.via); err != nil {
		c.mu.Unlock()
		if measured != nil {
			measured(err)
		}
		return nil, err
	}
	named := c.askOutcomeLocked(&req, opts.inTx)
	id, err := c.core.Execute(req)
	var r *request
	if err == nil {
		r = c.track(id, protocol.RequestExecute, opts.discard)
		r.subscribe = opts.subscribe
		r.measured = measured
		r.mql = req.MQL
		r.named = named
		c.flushLocked()
	}
	events := c.core.TakeEvents()
	c.mu.Unlock()
	c.dispatch(events)
	if err != nil {
		err = refused(err)
		if measured != nil {
			measured(err)
		}
		return nil, err
	}
	r.watch(ctx)
	return r, nil
}

// Result is the outcome of a statement: an affected count, done, or the rows it answered with.
type Result struct {
	// RowsAffected is the number of documents a statement that counts them changed, or -1 when it reported none.
	RowsAffected int64
	// HasRows is set when the statement answered with rows; Rows is how many, which Exec read and discarded.
	HasRows bool
	Rows    int64
	// StatementOutcome is set when the rows are the outcome of a statement that ran to completion, such as a write's
	// RETURNING, rather than the rows of a query.
	StatementOutcome bool
	// TotalCount is the statement's row count when RequestOptions asked for it, or -1.
	TotalCount int64
	// Message is the server's message for people, never parsed for meaning.
	Message string
	// TxID names the transaction BEGIN TRANSACTION began or JOIN TRANSACTION joined, when HasTxID is set.
	TxID    UUID
	HasTxID bool
	// SubscriptionID and SubscriptionKind name the subscription SUBSCRIBE made.
	SubscriptionID   string
	SubscriptionKind SubscriptionKind
	// SessionState is what the session held once the statement settled.
	SessionState SessionState
}

// outcome is the request's settled answer by the committed-outcome rule (requests.md#cancellation): an MqlOk, or rows
// a ResultEnd marks as a statement's outcome, are the result even when the request was cancelled; the rows of a
// query, an error that answers the cancellation (Error.AnswersCancellation), the notice that ended the session, and a
// request withdrawn before it was written are a cancellation; any other error is that error. It reports whether the
// answer is a result. An error that leaves a commit in doubt is that unknown outcome, never a cancellation, and so is the
// end of the connection under a statement that named its transaction.
func (r *request) outcome() (Result, error) {
	result := Result{RowsAffected: -1, TotalCount: -1}
	switch {
	case r.ok != nil:
		result.Message = r.ok.Message
		if r.ok.Kind == protocol.ResultAffected {
			result.RowsAffected = r.ok.AffectedCount
		}
		result.TxID, result.HasTxID = r.ok.TxID, r.ok.HasTxID
		result.SubscriptionID, result.SubscriptionKind = r.ok.SubscriptionID, r.ok.SubscriptionKind
		result.SessionState = r.ok.SessionState
		return result, nil
	case r.end != nil:
		result.HasRows = true
		result.Rows = r.rowsSeen
		result.StatementOutcome = r.end.StatementOutcome
		result.TotalCount = r.end.TotalCount
		result.SessionState = r.end.SessionState
		if r.cancelling && !r.end.StatementOutcome {
			return result, &CanceledError{Cause: r.cause, SessionState: r.end.SessionState}
		}
		return result, nil
	case r.serverErr != nil:
		if r.serverErr.OutcomeUnknown {
			return result, answeredUnknown(r.serverErr, r.serverErr.TxID)
		}
		if r.cancelling && r.serverErr.AnswersCancellation() {
			return result, &CanceledError{Cause: r.cause, Server: stopping(r.serverErr), SessionState: r.serverErr.SessionState}
		}
		return result, r.serverErr
	case errors.Is(r.failure, protocol.ErrWithdrawn):
		return result, &CanceledError{Cause: r.cause, Outcome: OutcomeNotSent}
	case r.cancelling && endNotice(r.failure) != nil:
		// The notice fails only requests the session never started, so the statement stopped without an outcome.
		return result, &CanceledError{Cause: r.cause, Server: stopping(endNotice(r.failure))}
	case r.named != nil && r.written && endNotice(r.failure) == nil && (r.schema == nil || r.discard):
		// Rows already on their way to the caller end in the connection's failure, as in every client.
		return result, unanswered(*r.named, "the statement", r.failure)
	}
	return result, r.failure
}

// sent reports whether the request was written to the connection's stream, as an answer from the server or the
// failure of a written request shows; one the client refused, withdrew, or failed before it was written reached no
// session (conventions.md#retrying-transactions). The caller holds r.mu.
func (r *request) sent() bool {
	return r.written || r.ok != nil || r.end != nil || r.serverErr != nil || r.schema != nil || r.connectOk != nil || r.resetOk != nil
}

// wasSent is sent for a request that may be nil, one the client refused before handing it to the connection, which
// reached no session.
// stopping is the server's error as the one that stopped a cancelled statement: a copy no retry follows, nil for nil.
func stopping(server *Error) *Error {
	if server == nil {
		return nil
	}
	stopped := *server
	stopped.Cancelled = true
	return &stopped
}

// leftNoTransaction reports whether the request succeeded and its answer reported a session without a transaction.
func (r *request) leftNoTransaction() bool {
	if r == nil {
		return false
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	switch {
	case r.ok != nil:
		return r.ok.SessionState&SessionTransaction == 0
	case r.end != nil:
		return r.end.SessionState&SessionTransaction == 0
	}
	return false
}

// wasCancelled reports whether the request's caller cancelled it before it settled, by its context or by closing its rows.
func (r *request) wasCancelled() bool {
	if r == nil {
		return false
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.cancelling
}

func (r *request) wasSent() bool {
	if r == nil {
		return false
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.sent()
}

// Exec runs a statement and returns its outcome, reading and discarding any rows it answers with. A statement is MQL
// text, its values named parameters (@name) passed as Named or NamedArgs arguments, and RequestOptions among them.
// When ctx is done, the statement is cancelled and its answer decides what Exec returns: a write that completed
// returns its result, never a cancellation.
func (c *Conn) Exec(ctx context.Context, mql string, args ...any) (Result, error) {
	result, _, err := c.exec(ctx, mql, args, nil, false)
	return result, err
}

// exec is Exec, made through the lease via when it is not nil, which also returns the statement's request once it
// settled, whose identifier places it among the connection's requests and which tells whether it was written to the
// stream (request.sent); nil when the client refused the statement before handing it to the connection. inTx marks a
// transaction's own statement.
func (c *Conn) exec(ctx context.Context, mql string, args []any, via *Lease, inTx bool) (Result, *request, error) {
	r, err := c.submit(ctx, mql, args, submitOptions{discard: true, traced: true, inTx: inTx, via: via})
	if err != nil {
		return Result{RowsAffected: -1, TotalCount: -1}, nil, err
	}
	<-r.finishedCh
	r.mu.Lock()
	defer r.mu.Unlock()
	result, err := r.outcome()
	return result, r, err
}

// Query runs a statement and returns once its answer began, with its rows to stream: the result schema and the rows
// as they arrive, read with Next or All. A statement answered without rows, such as a write, returns a Rows with no
// schema and no rows whose Result is its outcome. When ctx is done, the statement is cancelled and its answer decides
// what the rows report: rows a write returned are its result; the rest of a query's rows end in a *CanceledError.
func (c *Conn) Query(ctx context.Context, mql string, args ...any) (*Rows, error) {
	rows, _, err := c.query(ctx, mql, args, nil, false)
	return rows, err
}

// query is Query, made through the lease via when it is not nil, which also returns the statement's request, as exec
// does; nil when the client refused the statement before handing it to the connection.
func (c *Conn) query(ctx context.Context, mql string, args []any, via *Lease, inTx bool) (*Rows, *request, error) {
	r, err := c.submit(ctx, mql, args, submitOptions{traced: true, inTx: inTx, via: via})
	if err != nil {
		return nil, nil, err
	}
	for {
		r.mu.Lock()
		switch {
		case r.cancelling && !r.released:
			// Rows that arrive after a cancel are held until the answer says what they are.
		case r.released && (r.schema == nil || r.cancelling):
			result, err := r.outcome()
			schema := r.schema
			r.mu.Unlock()
			if err != nil {
				return nil, r, err
			}
			return newRows(r, schema, result), r, nil
		case r.schema != nil:
			schema := r.schema
			r.mu.Unlock()
			return newRows(r, schema, Result{}), r, nil
		}
		r.mu.Unlock()
		<-r.signal
	}
}

// newRows is the rows of an answer. Rows the caller drops unclosed are read to their end in the background once the
// garbage collector finds them, within the cancellation grace, so the connection serves the answers behind them.
func newRows(r *request, schema *protocol.ResultSchema, result Result) *Rows {
	rs := &Rows{req: r, schema: schema, result: result}
	runtime.AddCleanup(rs, (*request).abandon, r)
	return rs
}

// Rows are a statement's answer as it streams: its result schema and its rows, then its outcome. Rows hold the
// connection's answers behind them while unread, so a reader reads them to their end or closes them; leaving them
// early cancels the rest of the statement's answer, and rows dropped unclosed are read to their end in the background
// once they are collected. Rows are not safe for concurrent use.
type Rows struct {
	req     *request
	schema  *protocol.ResultSchema
	current protocol.Row
	result  Result
	err     error
	closed  bool
	settled bool
}

// Schema is the result schema, or nil for a statement answered without rows.
func (rs *Rows) Schema() *ResultSchema {
	return rs.schema
}

// Columns are the top-level column names, or nil without a schema.
func (rs *Rows) Columns() []string {
	if rs.schema == nil {
		return nil
	}
	return rs.schema.Names()
}

// Next advances to the next row, reporting false at the end of the rows or on a failure, which Err then returns.
func (rs *Rows) Next() bool {
	if rs.closed || rs.settled {
		return false
	}
	r := rs.req
	for {
		r.mu.Lock()
		// Once cancelled, rows are held until the terminal frame says whether they are a statement's outcome.
		hold := r.cancelling && (!r.released || r.end == nil || !r.end.StatementOutcome)
		if !hold && len(r.queue) > 0 {
			next := r.queue[0]
			r.queue[0] = queuedRow{}
			r.queue = r.queue[1:]
			r.queueBytes -= next.size
			r.mu.Unlock()
			notify(r.space)
			rs.current = next.row
			return true
		}
		if r.released {
			rs.result, rs.err = r.outcome()
			r.queue = nil
			r.mu.Unlock()
			rs.settled = true
			rs.current = protocol.Row{}
			return false
		}
		r.mu.Unlock()
		<-r.signal
	}
}

// Row is the current row.
func (rs *Rows) Row() Row {
	return rs.current
}

// Values are the current row's values, in column order.
func (rs *Rows) Values() []any {
	return rs.current.Values()
}

// Err is the failure that ended the rows, or nil once they ran to their end.
func (rs *Rows) Err() error {
	return rs.err
}

// Result is the statement's outcome, once Next reported the end of the rows.
func (rs *Rows) Result() Result {
	return rs.result
}

// Close stops reading the rows. A statement whose answer is still arriving is cancelled and the rest of its rows
// dropped as they arrive, so the connection serves the answers behind it.
func (rs *Rows) Close() error {
	if rs.closed {
		return nil
	}
	rs.closed = true
	r := rs.req
	r.mu.Lock()
	finished := r.finished
	r.discard = true
	r.queue = nil
	r.queueBytes = 0
	r.mu.Unlock()
	notify(r.space)
	if !finished {
		r.cancel(errRowsClosed)
	}
	return nil
}

var errRowsClosed = errors.New("mnemic: the rows were closed before their end")

// All yields every row, then the failure that ended them, if any; leaving the loop early closes the rows.
func (rs *Rows) All() iter.Seq2[Row, error] {
	return func(yield func(Row, error) bool) {
		defer rs.Close()
		for rs.Next() {
			if !yield(rs.current, nil) {
				return
			}
		}
		if rs.err != nil {
			yield(Row{}, rs.err)
		}
	}
}

// CanceledError is a statement its context cancelled, whose answer the cancellation table reports as cancellation:
// it was withdrawn before it was written, its rows were a query's, or the server answered with a Cancellation-class
// error. errors.Is(err, context.Canceled) and errors.Is(err, context.DeadlineExceeded) see the context's cause.
type CanceledError struct {
	// Cause is the context's cause, or why the rows were closed.
	Cause error
	// Outcome is OutcomeNotSent for a statement withdrawn before it was written, which therefore had no effect.
	Outcome RequestOutcome
	// Server is the error the server answered the cancelled statement with, when it did, of class Cancellation or of a
	// drain that stopped the statement as it was cancelled, or the notice that ended the session. Its Retryable says no.
	Server *Error
	// SessionState is what the session held once the statement settled, when the server answered.
	SessionState SessionState
}

func (e *CanceledError) Error() string {
	text := "mnemic: the statement was cancelled"
	if e.Outcome == OutcomeNotSent {
		text += " before it was sent"
	}
	if e.Cause != nil {
		text += ": " + e.Cause.Error()
	}
	return text
}

// Unwrap returns the cause and the server's error.
func (e *CanceledError) Unwrap() []error {
	var errs []error
	if e.Cause != nil {
		errs = append(errs, e.Cause)
	}
	if e.Server != nil {
		errs = append(errs, e.Server)
	}
	return errs
}
