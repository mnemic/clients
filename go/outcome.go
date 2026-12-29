// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"crypto/rand"
	"errors"
	"strings"

	"mnemic.io/go/protocol"
)

// commitOutcomeUnknown is the server's code for a commit whose outcome it cannot know, which the client gives a commit it
// wrote and never heard answered too.
const commitOutcomeUnknown = "COMMIT_OUTCOME_UNKNOWN"

// TxOutcomeUnknownError is a failure that leaves the client unable to tell whether a commit took effect
// (conventions.md#unknown-commit-outcomes): running the work again may apply it twice, and dropping it may lose it. It
// names the transaction, by which the program asks whatever keeps a record of the database's commits, and is still the
// error it was answered with: errors.As(err, &e) with var e *Error finds its class and its code. RunTx never runs work
// again after one, and Retryable says no whatever the class.
//
// A client reports so an error the server marked with the transaction it left in doubt, which a statement asks for with
// RequestOptions.ReportCommitOutcome, and a COMMIT answered COMMIT_OUTCOME_UNKNOWN. With the Config's
// ReportUnknownCommitOutcomes it reports so too a COMMIT, and a statement sent on its own, that it wrote and never heard
// answered, or whose rows broke off.
type TxOutcomeUnknownError struct {
	// TxID is the transaction that may have committed.
	TxID UUID
	// Server is the error the server answered, or, for a request never answered, an error of class Cancellation with the
	// code COMMIT_OUTCOME_UNKNOWN, the server's for a commit it cannot know.
	Server *Error
	// Cause is the connection's failure under a request that was written and never answered; nil for an answered one.
	Cause error
}

// Error renders the server's error, or what went unanswered and the connection's failure.
func (e *TxOutcomeUnknownError) Error() string {
	text := e.Server.Error() + " (whether transaction " + e.TxID.String() + " committed is unknown)"
	if e.Cause != nil {
		text += ": " + e.Cause.Error()
	}
	return text
}

// Unwrap returns the error with its class and code, and the connection's failure.
func (e *TxOutcomeUnknownError) Unwrap() []error {
	if e.Cause != nil {
		return []error{e.Server, e.Cause}
	}
	return []error{e.Server}
}

// answeredUnknown is the unknown outcome of tx's commit that the server's error reports, marked with tx.
func answeredUnknown(server *Error, tx UUID) error {
	marked := *server
	marked.OutcomeUnknown, marked.TxID = true, tx
	return &TxOutcomeUnknownError{TxID: tx, Server: &marked}
}

// unanswered is the unknown outcome of tx's commit whose request, what, was written and never answered, since the
// connection failed with cause.
func unanswered(tx UUID, what string, cause error) error {
	return &TxOutcomeUnknownError{TxID: tx, Cause: cause, Server: &Error{
		Class: ClassCancellation, Code: commitOutcomeUnknown, OutcomeUnknown: true, TxID: tx,
		Message: "The connection ended after " + what + " was written and before its answer arrived, so the transaction may have committed.",
	}}
}

// commitFailure is the failure err of the COMMIT r of a transaction the client began, whose identity is tx when hasTx is
// set: an unknown outcome when the server answered so, and, when the configuration asks for it, when the COMMIT was
// written and never answered; and err itself otherwise.
func (c *Conn) commitFailure(err error, r *request, tx UUID, hasTx bool) error {
	var (
		unknown  *TxOutcomeUnknownError
		server   *Error
		canceled *CanceledError
	)
	switch {
	case !hasTx || errors.As(err, &unknown) || errors.As(err, &canceled):
		return err
	case errors.As(err, &server):
		if server.Code == commitOutcomeUnknown {
			return answeredUnknown(server, tx)
		}
		return err
	case r != nil && (r.followed || c.cfg.ReportUnknownCommitOutcomes) && mayHaveCommitted(err, r.wasSent()):
		if cause := r.gaveUpFor(); cause != nil {
			// The caller stopped waiting, which is why the connection ended.
			err = errors.Join(err, &CanceledError{Cause: cause, Outcome: OutcomeUnknown})
		}
		return unanswered(tx, "the COMMIT", err)
	}
	return err
}

// askOutcomeLocked makes req, about to be handed to the core, say what its failure leaves of a commit, when the
// configuration asks for unknown outcomes: it asks for the outcome, and names a fresh transaction for a statement sent on
// its own while the session holds no transaction, joined transaction or migration, as the answer read last reports it,
// and no request awaits its answer, since one could change what the session holds before the statement runs, and a named
// statement inside a transaction is refused and ends it. It returns the transaction the statement names, nil for none; a
// statement's text never decides. The caller holds c.mu and hands req to the core under that hold.
func (c *Conn) askOutcomeLocked(req *protocol.ExecuteMql, inTx, question bool) *UUID {
	if !c.asksOutcomes() {
		return nil
	}
	req.Options.ReportCommitOutcome = true
	if req.Options.TxID != nil {
		return req.Options.TxID
	}
	holds := c.core.SessionState()&insideTransaction != 0
	if inTx || question || req.Options.Read != nil || holds || c.core.InFlight()+c.core.Queued() > 0 {
		return nil
	}
	fresh := newUUID()
	req.Options.TxID = &fresh
	return &fresh
}

// asksOutcomes reports whether a statement's error is to say what it leaves of a commit: when the configuration asks
// for it, and while a pool that follows a server group has the connection in use.
func (c *Conn) asksOutcomes() bool {
	return c.cfg.ReportUnknownCommitOutcomes || c.followed.Load()
}

// insideTransaction is what a session holds that a statement of its own would run inside of.
const insideTransaction = SessionTransaction | SessionJoinedTransaction | SessionMigration

// gaveUpFor is why the request's caller cancelled it, or nil.
func (r *request) gaveUpFor() error {
	r.mu.Lock()
	defer r.mu.Unlock()
	if !r.cancelling {
		return nil
	}
	return r.cause
}

// position is what the answer told of positions: that of the write or of the data read, or protocol.NoPosition, and
// whether it covers every write before it. Only the goroutine that dispatches the connection's events calls it.
func (r *request) position() (value int64, current bool) {
	value = protocol.NoPosition
	for _, a := range r.annotations {
		switch v := a.Value.(type) {
		case int64:
			if a.Name == "mnemic.position" && v >= 0 {
				value = v
			}
		case bool:
			current = current || a.Name == "mnemic.current" && v
		}
	}
	return value, current
}

// mayWrite reports whether the statement may have written something that lasts, as far as the client can know: it is no
// declared read and not the client's own question, and inside a transaction only its COMMIT writes, and what may commit
// beside it.
func (r *request) mayWrite() bool {
	if r.declared || r.question {
		return false
	}
	word := leadingWord(r.mql)
	if r.inside {
		return !strings.EqualFold(word, "ROLLBACK") && !savesNothingItself(r.mql)
	}
	return !(r.inTx && strings.EqualFold(word, "BEGIN"))
}

// losesPosition reports whether the statement, which settled and whose answer told a position when known is set, may
// have written something whose position nobody knows (server-groups.md#own-writes).
func (r *request) losesPosition(known bool) bool {
	if !r.mayWrite() {
		return false
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	var state SessionState
	switch {
	case r.ok != nil:
		state = r.ok.SessionState
	case r.end != nil:
		state = r.end.SessionState
	case r.settles:
		return false
	case r.serverErr != nil:
		return r.serverErr.OutcomeUnknown || r.serverErr.Code == commitOutcomeUnknown
	default:
		return r.written && endNotice(r.failure) == nil
	}
	return !known && state&insideTransaction == 0
}

// newUUID is a random UUID of version 4.
func newUUID() UUID {
	var u UUID
	_, _ = rand.Read(u[:])
	u[6] = u[6]&0x0F | 0x40
	u[8] = u[8]&0x3F | 0x80
	return u
}
