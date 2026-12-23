// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"crypto/rand"
	"errors"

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
// answered.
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
	case c.cfg.ReportUnknownCommitOutcomes && mayHaveCommitted(err, r.wasSent()):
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
func (c *Conn) askOutcomeLocked(req *protocol.ExecuteMql, inTx bool) *UUID {
	if !c.cfg.ReportUnknownCommitOutcomes {
		return nil
	}
	req.Options.ReportCommitOutcome = true
	if req.Options.TxID != nil {
		return req.Options.TxID
	}
	holds := c.core.SessionState()&(SessionTransaction|SessionJoinedTransaction|SessionMigration) != 0
	if inTx || holds || c.core.InFlight()+c.core.Queued() > 0 {
		return nil
	}
	fresh := newUUID()
	req.Options.TxID = &fresh
	return &fresh
}

// newUUID is a random UUID of version 4.
func newUUID() UUID {
	var u UUID
	_, _ = rand.Read(u[:])
	u[6] = u[6]&0x0F | 0x40
	u[8] = u[8]&0x3F | 0x80
	return u
}
