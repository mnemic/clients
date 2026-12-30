// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"context"
	"errors"
	"fmt"
	"math/rand/v2"
	"slices"
	"strings"
	"sync"
	"time"

	"mnemic.io/go/internal/group"
	"mnemic.io/go/protocol"
)

// Isolation is a transaction's isolation (transactions.md#isolation-levels).
type Isolation string

// The isolations: the default, snapshot, which the server applies when BEGIN names none, and serializable.
const (
	IsolationDefault      Isolation = ""
	IsolationSnapshot     Isolation = "SNAPSHOT"
	IsolationSerializable Isolation = "SERIALIZABLE"
)

// beginOperation is the operation of BEGIN TRANSACTION in the isolation asked for, which names it in its text even
// when it is none and the statement is refused.
func (cfg *Config) beginOperation(isolation Isolation) Operation {
	text, err := beginText(isolation)
	if err != nil {
		text = "BEGIN TRANSACTION ISOLATION " + string(isolation)
	}
	return cfg.operation("BEGIN", text)
}

func beginText(isolation Isolation) (string, error) {
	switch isolation {
	case IsolationDefault:
		return "BEGIN TRANSACTION", nil
	case IsolationSnapshot, IsolationSerializable:
		return "BEGIN TRANSACTION ISOLATION " + string(isolation), nil
	}
	return "", fmt.Errorf("mnemic: %q is no isolation; use IsolationSnapshot or IsolationSerializable", string(isolation))
}

// RetryPolicy says how often, and how patiently, a transaction runs again after a failure a retry can cure. A zero
// field takes its default. On a pool that follows a server group it is for conflicts and a lack of resources alone, and a
// change of the server has a time instead (server-groups.md#how-often-it-is-sent-again).
type RetryPolicy struct {
	// MaxAttempts is the most times the work runs, the first included: 5 by default, 1 for no retry, whatever ended it.
	MaxAttempts int
	// InitialDelay is the ceiling of the first backoff, 20 ms by default; each later ceiling doubles.
	InitialDelay time.Duration
	// MaxDelay is the largest backoff ceiling, 1 s by default.
	MaxDelay time.Duration
}

// Defaults of a RetryPolicy, the conventions' (conventions.md#defaults).
const (
	DefaultRetryAttempts     = 5
	DefaultRetryInitialDelay = 20 * time.Millisecond
	DefaultRetryMaxDelay     = time.Second
)

func (p RetryPolicy) resolved() RetryPolicy {
	if p.MaxAttempts <= 0 {
		p.MaxAttempts = DefaultRetryAttempts
	}
	if p.InitialDelay <= 0 {
		p.InitialDelay = DefaultRetryInitialDelay
	}
	if p.MaxDelay <= 0 {
		p.MaxDelay = DefaultRetryMaxDelay
	}
	return p
}

// limits are the policy for a pool that follows a server group.
func (p RetryPolicy) limits() group.Limits {
	p = p.resolved()
	return group.Limits{Attempts: p.MaxAttempts, PauseFirst: p.InitialDelay, PauseMost: p.MaxDelay}
}

// backoff is a full-jitter wait: a random time below a ceiling that doubles with each attempt up to MaxDelay.
func (p RetryPolicy) backoff(ctx context.Context, attempt int) error {
	timer := time.NewTimer(p.limits().Pause(attempt, rand.Float64()))
	defer timer.Stop()
	select {
	case <-timer.C:
		return nil
	case <-ctx.Done():
		return context.Cause(ctx)
	}
}

// TxOptions are a transaction's isolation and its retries.
type TxOptions struct {
	Isolation Isolation
	Retry     RetryPolicy
}

// ErrTxDone refuses a statement on a transaction that already ended.
var ErrTxDone = errors.New("mnemic: the transaction has ended; its handle runs no statement")

// Tx is one transaction's statements, on the connection it runs on (requests.md#pipelining-and-transactions):
// they are sent only behind the successful BEGIN, and COMMIT only once every one of them succeeded, so a statement
// that failed, even one the caller handled, makes Commit roll back. A Tx is safe for concurrent use; it ends with
// Commit or Rollback, and a Tx begun on a Lease also when the lease is released (conventions.md#connection-pools):
// the pool's reset rolls it back, and its connection may already be the next holder's, so its statements and its
// Commit are refused with ErrLeaseReleased, and its Rollback sends nothing and returns ErrTxDone.
type Tx struct {
	c *Conn
	// lease is the lease the transaction was begun on, whose release ends it; nil on a connection.
	lease *Lease
	id    UUID
	hasID bool
	mu    sync.Mutex
	// held is the transaction the session holds, when holds is set, by the answer of the last statement that ended or began
	// one, the request heldAt: the application may end the transaction with a statement and begin the next.
	held   UUID
	holds  bool
	heldAt uint32
	// opened is the request that began the transaction: the BEGIN, or the last one a statement of the application's was.
	opened uint32
	// failure is the first failure of a statement the transaction sent, failureID that statement's request
	// identifier; cleanup is set once any of its statements failed with ROLLBACK_CLEANUP_FAILED; ends are the failures
	// of statements refused unsent because the connection had ended, which report that end when the work returns one
	// (conventions.md#retrying-transactions).
	failure   error
	failureID uint32
	// tried is what the failure says for a pool that follows a server group.
	tried group.Attempt
	// final is set once nothing may run the attempt again: the caller had cancelled the statement whose failure is
	// failure, whatever answered it, or nothing at all; or that statement is a COMMIT of the work's own, written and
	// never answered, which may have committed; or a ROLLBACK the work sent failed.
	final bool
	// endedID is the first statement that succeeded and left the session without the transaction: the work's own COMMIT
	// or, when no statement failed before it, its ROLLBACK.
	endedID uint32
	cleanup bool
	ends    []error
	rows    []*request
	ended   bool
}

// Begin sends BEGIN TRANSACTION, with the isolation asked for, and returns the transaction once it was answered.
func (c *Conn) Begin(ctx context.Context, isolation Isolation) (*Tx, error) {
	return c.begin(ctx, isolation, nil)
}

// begin is Begin through the lease via when it is not nil, whose release ends the transaction it returns.
func (c *Conn) begin(ctx context.Context, isolation Isolation, via *Lease) (*Tx, error) {
	tx, _, err := c.beginRequest(ctx, isolation, via)
	return tx, err
}

// beginRequest is begin, which returns the BEGIN's request too, nil when none was handed to the connection.
func (c *Conn) beginRequest(ctx context.Context, isolation Isolation, via *Lease) (*Tx, *request, error) {
	text, err := beginText(isolation)
	if err != nil {
		return nil, nil, c.cfg.refuse(ctx, c.cfg.beginOperation(isolation), err)
	}
	result, r, err := c.exec(ctx, text, nil, via, true)
	if err != nil {
		return nil, r, err
	}
	return &Tx{c: c, lease: via, id: result.TxID, hasID: result.HasTxID, held: result.TxID, holds: result.HasTxID, opened: r.id}, r, nil
}

// ID is the transaction's identity, which JOIN TRANSACTION names.
func (tx *Tx) ID() (UUID, bool) {
	return tx.id, tx.hasID
}

// record keeps what the failure of a statement, the request r, tells the transaction
// (conventions.md#retrying-transactions). The first failure of a statement written to the stream decides it: an error
// the server answered, a Cancellation error included, or the connection's end under it, before its answer or while
// its rows arrived, a SessionTerminated or SessionEnded notice that failed it included. First is by the order the statements were
// written, which their request identifiers follow, not by when each failure is recorded: a query's rows that end in an
// error are recorded once the query settles, which may be after a statement written behind it failed. A statement
// never written aborted nothing, and why the client failed it says what it is: refused for what it holds, or with a
// *RefusedError on a connection that had not ended, it is nothing here, and refused or failed unwritten because the
// connection had ended, it reports that end, kept so the work's returning it decides as that end does. Rows the server ended as a prefix of a
// cancelled query failed nothing in the session.
func (tx *Tx) record(err error, r *request) {
	if err == nil {
		if r.leftNoTransaction() {
			tx.mu.Lock()
			if tx.endedID == 0 || r.id < tx.endedID {
				tx.endedID = r.id
			}
			tx.mu.Unlock()
		}
		tx.follow(r)
		return
	}
	sent := r.wasSent()
	final := r.wasCancelled() || (sent && strings.EqualFold(leadingWord(r.mql), "COMMIT") && mayHaveCommitted(err, sent))
	tx.mu.Lock()
	defer tx.mu.Unlock()
	if cleanupFailed(err) {
		tx.cleanup = true
	}
	var canceled *CanceledError
	switch {
	case !sent:
		if endedSession(err) {
			tx.ends = append(tx.ends, err)
		}
	case errors.As(err, &canceled) && canceled.Server == nil:
	case tx.failure == nil || r.id < tx.failureID:
		tx.failure, tx.failureID, tx.final, tx.tried = err, r.id, final, attemptOf(r, err)
	}
}

// follow keeps which transaction the session holds by the answer of a statement that ended or began one. The answers come
// here in any order, and the last by the order the statements were written counts.
func (tx *Tx) follow(r *request) {
	if boundary(r.mql) == "" {
		return
	}
	r.mu.Lock()
	answer, _ := r.outcome()
	r.mu.Unlock()
	tx.mu.Lock()
	defer tx.mu.Unlock()
	if r.id > tx.heldAt {
		tx.heldAt = r.id
		tx.held, tx.holds = answer.held(tx.held, tx.holds)
		if answer.SessionState&SessionTransaction != 0 && boundary(r.mql) == "BEGIN" {
			tx.opened = r.id
		}
	}
}

// endReported reports whether err is, or wraps, the failure of one of the transaction's statements that the
// connection's end failed unsent.
func (tx *Tx) endReported(err error) bool {
	tx.mu.Lock()
	defer tx.mu.Unlock()
	return slices.ContainsFunc(tx.ends, func(end error) bool { return errors.Is(err, end) })
}

// done reports whether the transaction ended, by Commit, Rollback or RunTx.
func (tx *Tx) done() bool {
	tx.mu.Lock()
	defer tx.mu.Unlock()
	return tx.ended
}

// givenBack reports whether the lease the transaction was begun on was released, which ended the transaction.
func (tx *Tx) givenBack() bool {
	return tx.lease != nil && tx.lease.isReleased()
}

// open refuses a statement on a transaction that ended with ErrTxDone, and on one whose lease was released with
// ErrLeaseReleased, before it is sent, recorded as an operation of its own (conventions.md#telemetry).
func (tx *Tx) open(ctx context.Context, mql string) error {
	if tx.done() {
		return tx.c.cfg.refuse(ctx, tx.c.cfg.operation(operationName(mql), mql), ErrTxDone)
	}
	if tx.givenBack() {
		return tx.c.cfg.refuse(ctx, tx.c.cfg.operation(operationName(mql), mql), ErrLeaseReleased)
	}
	return nil
}

// end marks the transaction ended without sending anything, as a release of its lease ends it.
func (tx *Tx) end() {
	tx.mu.Lock()
	tx.ended = true
	tx.mu.Unlock()
}

// began is the request that began the transaction the handle ends.
func (tx *Tx) began() uint32 {
	tx.mu.Lock()
	defer tx.mu.Unlock()
	return tx.opened
}

// rollback ends the transaction's session with ROLLBACK when it holds the transaction (rollback), and sends nothing
// once the lease it was begun on was released, whose pool's reset rolled it back.
func (tx *Tx) rollback() (refused bool, err error) {
	if tx.givenBack() {
		return false, nil
	}
	if refused, err = rollback(tx.c, tx.lease, tx.began()); errors.Is(err, ErrLeaseReleased) {
		return false, nil
	}
	return refused, err
}

// rollbackByHand is rollback for a transaction nothing runs again, whose ROLLBACK is reported when it was lost too.
func (tx *Tx) rollbackByHand() error {
	_, err := tx.rollback()
	return err
}

// rollbackAttempt is rollback for one that may run again: a ROLLBACK lost with its connection failed nothing, since the
// end of the session rolls the transaction back whether it ran or not.
func (tx *Tx) rollbackAttempt() error {
	if refused, err := tx.rollback(); refused {
		return err
	}
	return nil
}

// Exec runs a statement of the transaction.
func (tx *Tx) Exec(ctx context.Context, mql string, args ...any) (Result, error) {
	if err := tx.open(ctx, mql); err != nil {
		return Result{RowsAffected: -1, TotalCount: -1}, err
	}
	result, r, err := tx.c.exec(ctx, mql, args, tx.lease, true)
	tx.record(err, r)
	return result, err
}

// Query runs a statement of the transaction and streams its rows; rows still unread at Commit stay readable after it.
func (tx *Tx) Query(ctx context.Context, mql string, args ...any) (*Rows, error) {
	if err := tx.open(ctx, mql); err != nil {
		return nil, err
	}
	rows, r, err := tx.c.query(ctx, mql, args, tx.lease, true)
	if err != nil {
		tx.record(err, r)
		return nil, err
	}
	tx.mu.Lock()
	tx.rows = append(tx.rows, r)
	tx.mu.Unlock()
	return rows, nil
}

// settle ends the handle: it waits for every statement it started to answer, rows unread included, and returns the
// first failure of a statement it sent (Tx.record).
func (tx *Tx) settle() error {
	tx.mu.Lock()
	tx.ended = true
	rows := tx.rows
	tx.rows = nil
	tx.mu.Unlock()
	for _, r := range rows {
		r.unbind()
		<-r.finishedCh
		r.mu.Lock()
		_, err := r.outcome()
		r.mu.Unlock()
		tx.record(err, r)
	}
	tx.mu.Lock()
	defer tx.mu.Unlock()
	return tx.failure
}

// endedByWork reports whether the work ended the transaction itself, by a COMMIT or a ROLLBACK it sent, through the
// handle or as a statement (conventions.md#retrying-transactions). A failed statement makes the transaction abort-only,
// so one that ends it after that rolled it back, and the failure decides.
func (tx *Tx) endedByWork() bool {
	tx.mu.Lock()
	defer tx.mu.Unlock()
	return tx.endedID != 0 && (tx.failure == nil || tx.endedID < tx.failureID)
}

// stopped reports whether nothing may run the attempt again, whatever class its failure is of (Tx.final).
func (tx *Tx) stopped() bool {
	tx.mu.Lock()
	defer tx.mu.Unlock()
	return tx.final
}

// cleanupFailed reports whether a statement of the transaction failed with ROLLBACK_CLEANUP_FAILED.
func (tx *Tx) cleanupFailed() bool {
	tx.mu.Lock()
	defer tx.mu.Unlock()
	return tx.cleanup
}

// Commit sends COMMIT once every statement of the transaction answered successfully; after a failed statement it
// rolls back instead and returns that failure. A COMMIT the server answers with an Error committed nothing. The
// Commit of a transaction whose lease was released is refused with ErrLeaseReleased, and ends it. A COMMIT whose
// outcome the client cannot know returns a *TxOutcomeUnknownError naming the transaction the COMMIT was sent into, another
// than ID's once a statement of the application's ended that one and a second began the next: one the server answered so,
// and, with the Config's ReportUnknownCommitOutcomes, one written and never answered.
//
// A ROLLBACK Commit writes after a failed statement or a failed COMMIT that then fails, answered with an error or lost
// with its connection, closes the connection, and Commit returns the failure joined with the rollback's (conventions.md#retrying-transactions), so the failure still
// answers errors.As and ErrorType for its class and code.
func (tx *Tx) Commit(ctx context.Context) error {
	if err := tx.open(ctx, "COMMIT"); err != nil {
		if errors.Is(err, ErrLeaseReleased) {
			tx.end()
		}
		return err
	}
	if failure := tx.settle(); failure != nil {
		return withRollback(failure, tx.rollbackByHand())
	}
	_, r, err := tx.c.exec(ctx, "COMMIT", nil, tx.lease, true)
	if err != nil {
		tx.mu.Lock()
		held, holds := tx.held, tx.holds
		tx.mu.Unlock()
		err = tx.c.commitFailure(err, r, held, holds)
	}
	tx.record(err, r)
	if err != nil {
		return withRollback(err, tx.rollbackByHand())
	}
	return nil
}

// withRollback is failure, joined with the failure of the ROLLBACK written after it when that ROLLBACK failed.
func withRollback(failure, rollbackErr error) error {
	if rollbackErr != nil {
		return errors.Join(failure, rollbackErr)
	}
	return failure
}

// Rollback ends the transaction with ROLLBACK when the session still holds it. Once the transaction ended, or its
// lease was released, whose pool's reset rolled it back, it sends nothing and returns ErrTxDone, and measures no
// operation, since it is the cleanup a deferred Rollback runs after every Commit rather than a statement refused.
func (tx *Tx) Rollback(ctx context.Context) error {
	if tx.done() {
		return ErrTxDone
	}
	if tx.givenBack() {
		tx.end()
		return ErrTxDone
	}
	_ = tx.settle()
	r, err := rollbackWith(ctx, tx.c, tx.lease, tx.began())
	if !errors.Is(err, ErrLeaseReleased) {
		switch {
		case r.refused():
			// The session may still hold the transaction.
			tx.mu.Lock()
			tx.final = true
			tx.mu.Unlock()
		case r != nil:
			// One lost with its connection is that end, as under any other statement.
			tx.record(err, r)
		}
		return err
	}
	// The lease was released while the ROLLBACK was on its way, and refused it unsent: the pool's reset rolled back.
	return ErrTxDone
}

// rollback sends ROLLBACK when the session holds what the request opened began; a ROLLBACK that fails or does not answer
// within the connection's grace closes the connection, whose end rolls the session back. It reports refused when the server
// answered with an error. Made through the lease via, it is refused unsent with ErrLeaseReleased once via was released, whose
// pool's reset rolled the session back.
func rollback(c *Conn, via *Lease, opened uint32) (refused bool, err error) {
	ctx, cancel := context.WithTimeout(context.Background(), 2*c.cfg.cancelGrace())
	defer cancel()
	r, err := rollbackWith(ctx, c, via, opened)
	return r.refused(), err
}

// refused reports whether the server answered the request with an error.
func (r *request) refused() bool {
	if r == nil {
		return false
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.serverErr != nil
}

// rollbackWith is rollback within ctx (conventions.md#retrying-transactions). It sends ROLLBACK only while the
// session holds the transaction or the migration that the request opened began, as the answers read report. Another
// caller of the connection may have begun the one it holds, behind the end of this one, and nothing is sent into
// that; where one may begin before the ROLLBACK would run, the connection closes instead, so that every caller is
// told. A refused COMMIT ended it already, and a session that ended before the ROLLBACK was written, its connection
// faulted, closed or terminated, rolled it back with it, so nothing is sent and nothing failed; a ROLLBACK the client
// could not write for another reason closes the connection, whose end rolls the session back. A ROLLBACK written and
// failed is returned, and the connection closed: after one answered with an error the session may still hold the
// transaction, and one lost with its connection left no such session. Made through the lease via, a ROLLBACK the
// lease refused once it was released, since the connection may already be the next holder's, returns ErrLeaseReleased
// and touches the connection no further.
func rollbackWith(ctx context.Context, c *Conn, via *Lease, opened uint32) (*request, error) {
	c.mu.Lock()
	holds := c.core.Phase() == protocol.PhaseReady && c.opened == opened
	unsure := holds && c.admitLocked(via) == nil && c.mayBeginAnotherLocked()
	c.mu.Unlock()
	if !holds {
		return nil, nil
	}
	if unsure {
		_ = c.closeWith(&ConnectionError{Message: "a ROLLBACK could have ended the transaction of another call on the connection, so the connection is closed"})
		return nil, nil
	}
	_, r, err := c.exec(ctx, "ROLLBACK", nil, via, true)
	switch {
	case err == nil:
		return r, nil
	case errors.Is(err, ErrLeaseReleased):
		return r, err
	case !r.wasSent():
		if !endedSession(err) {
			_ = c.closeWith(&ConnectionError{Message: "the transaction's ROLLBACK could not be sent, so the connection is closed", Err: err})
		}
		return nil, nil
	}
	_ = c.closeWith(&ConnectionError{Message: "the transaction's ROLLBACK failed, so the connection is closed", Err: err})
	return r, err
}

// ended reports whether the connection's session ended: the connection faulted, closed, reached the end of its stream
// or read the notice that ended the session, so it runs no further statement.
func (c *Conn) ended() bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.core.Phase() != protocol.PhaseReady
}

// attemptFailure is one attempt's failure: whether it certainly committed nothing, whether its decisive failure is of
// a class a retry may cure or ended the session, and whether nothing may run again, as after a failed ROLLBACK.
type attemptFailure struct {
	err              error
	committedNothing bool
	retryable        bool
	sessionEnded     bool
	final            bool
	// tried is what the failure says for a pool that follows a server group, and tx the transaction, once there was one.
	tried group.Attempt
	tx    UUID
	hasID bool
}

// inDoubt reports whether the attempt's COMMIT may have taken effect.
func (f *attemptFailure) inDoubt() bool {
	return f.tried.CommitWritten && (f.tried.End == group.Lost || f.tried.Outcome == group.InDoubt)
}

// begun is how an attempt ended whose BEGIN was written: nothing of it counts as not written then, and the end of the
// connection before its COMMIT was written took everything back (server-groups.md#what-is-sent-again).
func begun(tried group.Attempt) group.Attempt {
	if tried.End == group.NotWritten || tried.End == group.Lost {
		tried.End = group.NotRun
	}
	return tried
}

// endsTransaction reports whether a statement ends the transaction it runs in, by its first word.
func endsTransaction(mql string) bool {
	word := leadingWord(mql)
	return strings.EqualFold(word, "COMMIT") || strings.EqualFold(word, "ROLLBACK")
}

// savesNothingItself reports whether all that a statement of a transaction did goes with the session that ends, by its first
// word. What commits before the transaction does, such as COMMIT, or beside it, such as GRANT, an online index build or a
// statement a server plugin adds, has no list that stays complete, so these are the ones known to do neither
// (server-groups.md#what-is-sent-again).
func savesNothingItself(mql string) bool {
	switch strings.ToUpper(leadingWord(mql)) {
	case "FROM", "WITH", "INSERT", "UPDATE", "REPLACE", "DELETE", "SEAL", "UNSEAL":
		return true
	}
	return false
}

// triedByWork is how an attempt ended that failed with an error of the work's own; ended says that this reports the end
// of the connection.
func triedByWork(err error, ended bool) group.Attempt {
	if ended {
		return group.Attempt{End: group.NotRun}
	}
	if server := answered(err); server != nil && server.Retryable() {
		return group.Attempt{End: group.Answered, Class: server.Class, Outcome: group.NothingWritten}
	}
	return group.Attempt{End: group.Answered, Class: ClassUser}
}

// retryable reports whether a failure is of a class a retry may cure, and never the caller's cancellation, whatever
// error of the server's stopped the statement (conventions.md#cancellation).
func retryable(err error) bool {
	var (
		canceled *CanceledError
		server   *Error
	)
	return !errors.As(err, &canceled) && !errors.As(err, new(*NoServerError)) && errors.As(err, &server) && server.Retryable()
}

// cleanupFailed reports a ROLLBACK_CLEANUP_FAILED: the database refuses ordinary statements until it is reopened.
func cleanupFailed(errs ...error) bool {
	for _, err := range errs {
		var server *Error
		if errors.As(err, &server) && server.Code == "ROLLBACK_CLEANUP_FAILED" {
			return true
		}
	}
	return false
}

// ended is an attempt's failure, reported as failure, once its ROLLBACK ran (conventions.md#retrying-transactions):
// decisive is the failure that decides what follows, a retry when it is of a retryable class or, with sessionEnded,
// when it is the end of the session before COMMIT was written. A ROLLBACK answered with an error stops the retries,
// reported joined with the attempt's failure, since the session may still hold the transaction, and so does a
// ROLLBACK_CLEANUP_FAILED from any statement of the attempt, cleanup, or from the failures themselves.
func ended(failure, decisive error, sessionEnded bool, rollbackErr error, committedNothing, cleanup bool) *attemptFailure {
	if rollbackErr != nil {
		return &attemptFailure{err: withRollback(failure, rollbackErr), committedNothing: committedNothing, final: true}
	}
	if cleanup || cleanupFailed(failure, decisive) {
		return &attemptFailure{err: failure, committedNothing: committedNothing, final: true}
	}
	return &attemptFailure{err: failure, committedNothing: committedNothing, retryable: retryable(decisive), sessionEnded: sessionEnded}
}

// endedSession reports whether a failure ended the session: the connection failed, faulted or ended, or the server
// ended the session, whose end rolled its transaction back. The caller's cancellation of a statement that the notice of
// the session's end failed is no such end: it is the cancellation (conventions.md#cancellation).
func endedSession(err error) bool {
	var (
		canceled   *CanceledError
		connection *ConnectionError
		fault      *ProtocolError
	)
	if errors.As(err, &canceled) {
		return false
	}
	return errors.As(err, &connection) || errors.As(err, &fault) || sessionTerminated(err)
}

// sessionTerminated reports whether a failure is the SessionTerminated or SessionEnded notice that ended its session, the
// error SESSION_TERMINATED or SESSION_ENDED without a session state, which an Error frame of that code always carries
// (connection.md#session-termination).
func sessionTerminated(err error) bool {
	return endNotice(err) != nil
}

// endNotice is the SessionTerminated or SessionEnded notice a failure reports, or nil.
func endNotice(err error) *Error {
	var server *Error
	if errors.As(err, &server) && !server.HasSessionState && (server.Code == "SESSION_TERMINATED" || server.Code == "SESSION_ENDED") {
		return server
	}
	return nil
}

// mayHaveCommitted reports whether a failed COMMIT, sent when it was written to the stream, may have committed: one
// written whose answer never came, and one whose outcome is unknown, whatever its class. Any other Error answering it, a notice that ended the session, which fails only
// requests the session never started, a cancellation the server reported and a COMMIT never written, refused or
// withdrawn, committed nothing.
func mayHaveCommitted(err error, sent bool) bool {
	var (
		unknown    *TxOutcomeUnknownError
		canceled   *CanceledError
		connection *ConnectionError
		fault      *ProtocolError
		server     *Error
	)
	switch {
	case !sent:
		return false
	case errors.As(err, &unknown):
		return true
	case errors.As(err, &canceled):
		return false
	case errors.As(err, &connection):
		return connection.Outcome != OutcomeNotSent
	case errors.As(err, &fault):
		return fault.Outcome != OutcomeNotSent
	case errors.As(err, &server):
		return false
	}
	return true
}

// attempt runs one attempt of a transaction on a connection (conventions.md#retrying-transactions). One failure
// decides what follows it: the first failure of a statement the transaction sent, one the work caught included,
// whatever the work returned; without one, the failure that ended the attempt, its BEGIN's, the work's own or its
// COMMIT's. A statement its caller had cancelled runs nothing again, whatever answered it, or nothing at all. Otherwise
// the failure's class decides a retry, and so does whether it is the end of the session, which a statement refused
// because the connection had ended reports when the work returns it. On a lease's connection, the lease's release
// ends the attempt's transaction (conventions.md#connection-pools): its BEGIN and COMMIT are refused then, and no
// ROLLBACK is sent. Work that ended the transaction itself gets no COMMIT and no ROLLBACK, and never runs again.
//
// settles says that the pool settles a COMMIT whose answer is lost.
func attempt(ctx context.Context, c *Conn, lease *Lease, isolation Isolation, work func(*Tx) error, settles bool) *attemptFailure {
	if lease != nil && lease.isReleased() {
		return &attemptFailure{err: c.cfg.refuse(ctx, c.cfg.beginOperation(isolation), ErrLeaseReleased), committedNothing: true, final: true}
	}
	tx, r, err := c.beginRequest(ctx, isolation, lease)
	if err != nil {
		failed := ended(err, err, endedSession(err), nil, true, false)
		failed.tried = attemptOf(r, err)
		return failed
	}
	worked := runWork(tx, work)
	statement := tx.settle()
	failure := worked
	if failure == nil {
		failure = statement
	}
	if failure == nil && ctx.Err() != nil {
		failure = &CanceledError{Cause: context.Cause(ctx)}
	}
	if tx.endedByWork() {
		// What the work ended is done: no COMMIT follows, and nothing runs again, whatever failed after it.
		if failure = worked; failure == nil {
			return nil
		}
		return &attemptFailure{err: failure, final: true}
	}
	if failure != nil {
		decisive, sessionEnded, tried := statement, endedSession(statement), begun(tx.tried)
		if statement == nil {
			decisive, sessionEnded = failure, tx.endReported(failure)
			tried = triedByWork(failure, sessionEnded)
		}
		attempted := ended(failure, decisive, sessionEnded, tx.rollbackAttempt(), true, tx.cleanupFailed())
		attempted.tried = tried
		attempted.final = attempted.final || tx.stopped()
		return attempted
	}
	if tx.givenBack() {
		// The work released the lease: the pool's reset rolled the transaction back.
		return &attemptFailure{err: c.cfg.refuse(ctx, c.cfg.operation("COMMIT", "COMMIT"), ErrLeaseReleased), committedNothing: true, final: true}
	}
	r, err = c.submit(ctx, "COMMIT", nil, submitOptions{discard: true, traced: true, inTx: true, via: lease, settles: settles})
	if _, r, err := executed(r, err); err != nil {
		tried, sent := attemptOf(r, err), r.wasSent()
		if !sent {
			tried = begun(tried)
		}
		err = c.commitFailure(err, r, tx.id, tx.hasID)
		failed := ended(err, err, endedSession(err), tx.rollbackAttempt(), !mayHaveCommitted(err, sent), false)
		failed.tried, failed.tx, failed.hasID = tried, tx.id, tx.hasID
		failed.tried.CommitWritten = sent
		return failed
	}
	return nil
}

// runWork runs the caller's work, rolling the transaction back before a panic goes on.
func runWork(tx *Tx, work func(*Tx) error) (err error) {
	panicking := true
	defer func() {
		if panicking {
			_ = tx.settle()
			_ = tx.rollbackAttempt()
		}
	}()
	err = work(tx)
	panicking = false
	return err
}

// runTx runs a transaction with retries (conventions.md#retrying-transactions), as the failure that decides each
// attempt says: one of a retryable class runs the attempt again on the same connection, or on another once that
// connection ended; the end of the session before COMMIT was written runs it again on another connection; nothing
// runs again after any other failure, nor after a COMMIT whose outcome is unknown. Another connection is the next one
// open supplies when reconnects is set; without it the failure is reported instead.
//
// An attempt that sends no BEGIN, refused, withdrawn or given no connection, is measured as that BEGIN, as a statement
// that finds no connection is (conventions.md#telemetry). On the connection of the application's lease, released while
// the work runs, no attempt runs again: the lease has no connection to run one on (conventions.md#connection-pools).
func runTx(ctx context.Context, cfg *Config, opts TxOptions, reconnects bool, open func() (*Conn, func(), error), work func(*Tx) error, lease *Lease) error {
	if _, err := beginText(opts.Isolation); err != nil {
		return cfg.refuse(ctx, cfg.beginOperation(opts.Isolation), err)
	}
	if ctx.Err() != nil {
		err := &CanceledError{Cause: context.Cause(ctx), Outcome: OutcomeNotSent}
		cfg.failedOperation(ctx, cfg.beginOperation(opts.Isolation), err)
		return err
	}
	c, release, err := open()
	if err != nil {
		cfg.failedOperation(ctx, cfg.beginOperation(opts.Isolation), err)
		return err
	}
	defer func() { release() }()
	policy := opts.Retry.resolved()
	for number := 1; ; number++ {
		failure := attempt(ctx, c, lease, opts.Isolation, work, false)
		if failure == nil {
			return nil
		}
		curable := !failure.final && failure.committedNothing && (failure.retryable || failure.sessionEnded)
		if !curable || number >= policy.MaxAttempts || (lease != nil && lease.isReleased()) ||
			ctx.Err() != nil && errors.As(failure.err, new(*CanceledError)) {
			return failure.err
		}
		elsewhere := failure.sessionEnded || c.ended()
		if elsewhere && !reconnects {
			return failure.err
		}
		if elsewhere {
			// The connection that ended goes back first, so the pool replaces it while the attempt waits.
			release()
			release = func() {}
		}
		if policy.backoff(ctx, number) != nil {
			// The caller gave up between two attempts, which is what ended them, and not the failure before.
			err := notSent(ctx)
			cfg.failedOperation(ctx, cfg.beginOperation(opts.Isolation), err)
			return err
		}
		if elsewhere {
			if c, release, err = open(); err != nil {
				release = func() {}
				cfg.failedOperation(ctx, cfg.beginOperation(opts.Isolation), err)
				return err
			}
		}
	}
}

// RunTx runs work inside one transaction on this connection and commits it, running it again after a failure of a
// retryable class, Transient, Conflict or ResourcePressure, within opts.Retry; a COMMIT written and not answered has
// an unknown outcome and is never retried, and a connection that ended is not replaced: a failure that would run the
// work again on another connection is returned. work may run more than once, so effects outside the database belong
// after RunTx returns; a statement that failed inside it, even one work handled, rolls the transaction back.
func (c *Conn) RunTx(ctx context.Context, opts TxOptions, work func(tx *Tx) error) error {
	return runTx(ctx, c.cfg, opts, false, func() (*Conn, func(), error) { return c, func() {}, nil }, work, nil)
}

// BatchStatement is one statement of a batch: MQL text and its arguments, as Exec takes them.
type BatchStatement struct {
	MQL  string
	Args []any
}

// BatchError is a batch that stopped: the statement at Index failed or was cancelled. Index is -1 when BEGIN TRANSACTION
// failed and the number of statements when COMMIT did; Results are the answers before it. Nothing the batch sent committed
// but what a COMMIT among its statements committed that Results hold, and each statement that ran outside a transaction,
// behind such a COMMIT or a ROLLBACK, since it commits by itself: one whose answer the end of the connection took may be
// saved too. Once something of the batch is saved so, the server's error it holds is never Retryable, since running the batch
// again would apply that twice.
//
// A context that ended is a batch's error too, which holds the *CanceledError: Results tell whether something was saved
// before it. A COMMIT of the client's whose
// outcome it cannot know is no such error: Batch then returns a *TxOutcomeUnknownError naming the transaction that COMMIT
// was sent into or, for one written and never answered without the Config's ReportUnknownCommitOutcomes, the connection's
// failure, whose message says that the batch may have committed. Nor is a COMMIT among the statements that was written and
// never answered: it is that failure of the connection whatever the Config asks for, since what stands behind it is not
// saved and its transaction says nothing of the batch.
type BatchError struct {
	Index   int
	Results []Result
	Err     error
}

func (e *BatchError) Error() string {
	at := "statement " + fmt.Sprint(e.Index)
	if e.Index < 0 {
		at = "BEGIN TRANSACTION"
	}
	return "mnemic: the batch stopped at " + at + ": " + e.Err.Error()
}

// Unwrap returns the failure that stopped the batch.
func (e *BatchError) Unwrap() error {
	return e.Err
}

var errBatchStopped = errors.New("mnemic: the batch stopped at an earlier statement")

// Batch runs statements as one atomic batch by the batch recipe of the requests page: BEGIN TRANSACTION and its
// answer; every statement sent behind it as the pending window has room and answered in order; COMMIT once every
// answer succeeded. At the first failure, or when ctx ends, it withdraws the statements not written yet, sends one
// CancelRequest for each written and unanswered, reads their answers, rolls back when the session still holds the
// transaction and returns a *BatchError. Every statement is checked before anything is sent. A batch does not retry,
// and is one operation for telemetry, BATCH, its own statements none.
//
// The statements may end the transaction with a COMMIT or a ROLLBACK of their own and begin another. Such a statement is
// sent once every statement before it succeeded, and nothing behind it before it did. Outside a transaction the statements
// go one at a time, each once the one before succeeded, and each commits by itself. When the statements ended their last
// transaction themselves, Batch sends no COMMIT and returns their answers.
func (c *Conn) Batch(ctx context.Context, statements []BatchStatement, opts BatchOptions) ([]Result, error) {
	results, _, err := c.runBatch(ctx, statements, opts, nil)
	return results, err
}

// runBatch is Batch, on the connection of lease when it is not nil, whose release refuses the statement or the COMMIT
// the batch would send next and leaves its ROLLBACK to the pool's reset (conventions.md#connection-pools).
// It says too how the batch ended, for a pool that follows a server group.
func (c *Conn) runBatch(ctx context.Context, statements []BatchStatement, opts BatchOptions, lease *Lease) ([]Result, group.Attempt, error) {
	measured := c.cfg.startOperation(ctx, c.cfg.batchOperation(statements))
	end := func(results []Result, tried group.Attempt, err error) ([]Result, group.Attempt, error) {
		if measured != nil {
			measured(err)
		}
		return results, tried, err
	}
	begin, err := beginText(opts.Isolation)
	if err != nil {
		return end(nil, attemptOf(nil, nil), refused(err))
	}
	// An empty batch sends nothing, not even its BEGIN TRANSACTION (conventions.md#batches).
	if len(statements) == 0 {
		return end([]Result{}, group.Attempt{}, nil)
	}
	compiled := make([]protocol.ExecuteMql, len(statements))
	for i, st := range statements {
		req, asked, err := compile(st.MQL, st.Args)
		if err == nil {
			err = asked.inTransaction()
		}
		if err == nil {
			err = protocol.CheckExecute(req)
		}
		if err != nil {
			return end(nil, attemptOf(nil, nil), &BatchError{Index: i, Err: refused(err)})
		}
		compiled[i] = req
	}
	results, tried, err := c.batch(ctx, begin, compiled, lease)
	if tried.End != group.NotWritten && slices.ContainsFunc(statements, func(st BatchStatement) bool { return !savesNothingItself(st.MQL) }) {
		// Something of it may be saved for good, so it is never sent again.
		tried = attemptOf(nil, nil)
	}
	return end(results, tried, err)
}

// batchOperation is a batch's operation for telemetry.
func (cfg *Config) batchOperation(statements []BatchStatement) Operation {
	texts := make([]string, len(statements))
	for i, st := range statements {
		texts[i] = st.MQL
	}
	name, text, batch, size := batchOperation(texts)
	op := cfg.operation(name, text)
	op.Batch, op.BatchSize = batch, size
	return op
}

// BatchOptions are a batch's isolation.
type BatchOptions struct {
	Isolation Isolation
}

func (c *Conn) batch(ctx context.Context, begin string, statements []protocol.ExecuteMql, lease *Lease) ([]Result, group.Attempt, error) {
	fails := attemptOf(nil, nil)
	released := func() bool { return lease != nil && lease.isReleased() }
	if released() {
		return nil, fails, &BatchError{Index: -1, Err: ErrLeaseReleased}
	}
	// A batch whose statements leave its transaction alone goes out whole.
	whole := !slices.ContainsFunc(statements, isBoundary)
	opened, beginning, err := c.untraced(ctx, begin, lease)
	if err != nil {
		tried := attemptOf(beginning, err)
		if beginning.wasSent() {
			tried = begun(tried)
		}
		return nil, tried, &BatchError{Index: -1, Err: err}
	}
	var (
		results = make([]Result, 0, len(statements))
		state   = opened.SessionState
		// stopped is the statement whose answer stopped the batch, and behind those of its piece behind it.
		stopped *request
		behind  []*request
		failure error
		tried   group.Attempt
		// saved is set once something of the batch is saved for good, and over once its last statement to change what the
		// session holds ended that: what the session holds after it is another caller's.
		saved, over bool
		// began is the request that began the batch's transaction or migration.
		began = beginning.id
	)
	reported := func(index int, err, rollbackErr error) error {
		if saved {
			err, rollbackErr = afterSave(err), afterSave(rollbackErr)
		}
		return &BatchError{Index: index, Results: results, Err: withRollback(err, rollbackErr)}
	}
	for failure == nil && len(results) < len(statements) {
		piece := statements[len(results):]
		piece = piece[:pieceOf(piece, whole || !over && state&SessionTransaction != 0)]
		var requests []*request
		switch {
		case released():
			failure = ErrLeaseReleased
		case len(results) > 0 && ctx.Err() != nil:
			failure = &CanceledError{Cause: context.Cause(ctx), Outcome: OutcomeNotSent}
		default:
			requests, failure = c.queue(ctx, piece, lease)
		}
		if failure != nil {
			tried = begun(attemptOf(nil, failure))
		}
		for i, r := range requests {
			<-r.finishedCh
			r.mu.Lock()
			result, err := r.outcome()
			r.mu.Unlock()
			if err != nil {
				failure, tried, stopped, behind = err, begun(attemptOf(r, err)), r, requests[i+1:]
				break
			}
			results = append(results, result)
			if !whole {
				if word := boundary(r.mql); word != "" {
					saved, over = saved || word == "COMMIT", result.SessionState&insideTransaction == 0
					if word == "BEGIN" {
						began = r.id
					}
				} else {
					saved = saved || state&insideTransaction == 0
				}
				state = result.SessionState
			}
		}
	}
	if failure != nil {
		// One CancelRequest for each statement written and unanswered, the unwritten ones withdrawn, their answers
		// read, and the transaction rolled back.
		for _, r := range behind {
			r.cancel(errBatchStopped)
		}
		for _, r := range behind {
			<-r.finishedCh
		}
		var rollbackErr error
		if !released() {
			if refused, err := rollback(c, lease, began); refused {
				// The session may still hold the transaction, so nothing runs again.
				tried, rollbackErr = fails, err
			}
		}
		if stopped != nil && boundary(stopped.mql) == "COMMIT" && attemptOf(stopped, failure).End == group.Lost {
			return nil, tried, batchInDoubt(failure, "a COMMIT among the batch's statements")
		}
		return nil, tried, reported(len(results), failure, rollbackErr)
	}
	if over {
		// The statements ended the transaction themselves, and there is none left to commit.
		return results, group.Attempt{}, nil
	}
	if released() {
		return nil, fails, reported(len(statements), ErrLeaseReleased, nil)
	}
	if _, r, err := c.untraced(ctx, "COMMIT", lease); err != nil {
		tried := attemptOf(r, err)
		if !r.wasSent() {
			tried = begun(tried)
		}
		var rollbackErr error
		if !released() {
			refused := false
			if refused, rollbackErr = rollback(c, lease, began); refused {
				tried = fails
			} else {
				rollbackErr = nil
			}
		}
		// A batch's error says that nothing of it committed, which an unknown outcome does not.
		held, known := heldAfter(opened, results)
		if err = c.commitFailure(err, r, held, known); errors.As(err, new(*TxOutcomeUnknownError)) {
			return nil, tried, err
		}
		if mayHaveCommitted(err, r.wasSent()) {
			return nil, tried, batchInDoubt(err, "the batch's COMMIT")
		}
		return nil, tried, reported(len(statements), err, rollbackErr)
	}
	return results, group.Attempt{}, nil
}

// queue hands a piece of a batch to the connection at once: the core writes each statement as the pending window has room.
// It returns the requests it handed over, and why it handed over no more.
func (c *Conn) queue(ctx context.Context, piece []protocol.ExecuteMql, lease *Lease) ([]*request, error) {
	requests := make([]*request, 0, len(piece))
	c.mu.Lock()
	failure := c.admitLocked(lease)
	sentAt := c.link.f.now()
	for _, req := range piece {
		if failure != nil {
			break
		}
		c.askOutcomeLocked(&req, true, false)
		var id uint32
		if id, failure = c.core.Execute(req); failure == nil {
			r := c.trackStatement(id, req.MQL, true)
			r.inTx, r.sentAt = true, sentAt
			requests = append(requests, r)
		}
	}
	c.flushLocked()
	events := c.core.TakeEvents()
	c.mu.Unlock()
	c.dispatch(events)
	for _, r := range requests {
		r.watch(ctx)
	}
	return requests, failure
}

// ownWork is what a session holds that a ROLLBACK ends: a transaction it began, or a migration, which nothing else ends
// when the caller stopped the batch that began it.
const ownWork = SessionTransaction | SessionMigration

// boundary is the first word of a statement that changes which transaction or migration the session holds, in capitals, or
// empty for any other statement.
func boundary(mql string) string {
	switch word := strings.ToUpper(leadingWord(mql)); word {
	case "BEGIN", "COMMIT", "ROLLBACK", "JOIN", "ABORT":
		return word
	}
	return ""
}

func isBoundary(req protocol.ExecuteMql) bool { return boundary(req.MQL) != "" }

// pieceOf is how many of a batch's statements that are left, one at least, are written without waiting for each other's
// answers. holds says that the session holds a transaction it began. A boundary goes alone, once everything before it
// succeeded and before anything behind it is written, since the server runs what stands behind an error, and a failed read
// leaves a transaction that a COMMIT behind it would commit. Outside a transaction the session began each statement goes
// alone, since it commits by itself.
func pieceOf(left []protocol.ExecuteMql, holds bool) int {
	if !holds {
		return 1
	}
	if next := slices.IndexFunc(left, isBoundary); next >= 0 {
		return max(next, 1)
	}
	return len(left)
}

// afterSave is a failure of a batch of which something is saved, nil for nil: the server's error is a copy no retry
// follows, also where it is why the connection ended.
func afterSave(err error) error {
	switch e := err.(type) {
	case *Error:
		kept := *e
		kept.BatchSaved = true
		return &kept
	case *ConnectionError:
		kept := *e
		kept.Err = afterSave(e.Err)
		return &kept
	}
	return err
}

// heldAfter is the transaction a batch's session holds once it answered its BEGIN TRANSACTION and its statements, as their
// answers report it by their session state and the transaction they name; known is false when it holds none it began, or
// none the client can name. A statement of the batch may end the transaction and another begin the next.
func heldAfter(opened Result, results []Result) (tx UUID, known bool) {
	tx, known = opened.TxID, opened.HasTxID
	for _, answer := range results {
		tx, known = answer.held(tx, known)
	}
	return tx, known
}

// held is the transaction the session holds once it gave the answer, tx being the one it held before, if known: none
// when the answer reports none the session began, and else the one the answer names, if it names one.
func (answer Result) held(tx UUID, known bool) (UUID, bool) {
	switch {
	case answer.SessionState&SessionTransaction == 0:
		return tx, false
	case answer.HasTxID:
		return answer.TxID, true
	}
	return tx, known
}

// batchInDoubt is the connection's failure under what, a batch's COMMIT or one among its statements, written and never
// answered, where no transaction is named: the same kind of error, which says what running the batch again may do.
func batchInDoubt(err error, what string) error {
	text := "the connection ended before " + what + " was answered, so the outcome of the commit is unknown, and running the batch again may apply it twice"
	var fault *ProtocolError
	if errors.As(err, &fault) {
		return &ProtocolError{Category: fault.Category, Message: text + ": " + fault.Message, Outcome: fault.Outcome, Err: err}
	}
	return &ConnectionError{Message: text, Outcome: OutcomeUnknown, Err: err}
}

// untraced runs a statement without measuring it, as a batch's own statements are, made through the lease via when
// it is not nil, with its request, nil when the client refused it before handing it to the connection.
func (c *Conn) untraced(ctx context.Context, mql string, via *Lease) (Result, *request, error) {
	r, err := c.submit(ctx, mql, nil, submitOptions{discard: true, inTx: true, via: via})
	if err != nil {
		return Result{RowsAffected: -1, TotalCount: -1}, nil, err
	}
	<-r.finishedCh
	r.mu.Lock()
	defer r.mu.Unlock()
	result, err := r.outcome()
	return result, r, err
}
