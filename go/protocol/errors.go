// SPDX-License-Identifier: Apache-2.0

package protocol

import (
	"fmt"
	"strings"
)

// ErrorClass is the class of an error the server reports, the byte that tells a client what to do about it
// (requests.md#error-classes). An ErrorClass is itself an error, so errors.Is(err, ClassConflict) is true for every
// *ServerError of that class.
type ErrorClass uint8

// The error classes, by their byte on the wire.
const (
	ClassUser ErrorClass = iota
	ClassTransient
	ClassConflict
	ClassCancellation
	ClassValidation
	ClassResourcePressure
	ClassStructuralCorruption
	ClassContractViolation
	ClassPluginFault
	ClassInternal
)

var errorClassNames = [...]string{
	"User", "Transient", "Conflict", "Cancellation", "Validation", "ResourcePressure", "StructuralCorruption",
	"ContractViolation", "PluginFault", "Internal",
}

// String is the class's name as the errors page spells it, such as "Conflict".
func (c ErrorClass) String() string {
	if int(c) < len(errorClassNames) {
		return errorClassNames[c]
	}
	return fmt.Sprintf("ErrorClass(%d)", uint8(c))
}

// Error makes a class usable as the target of errors.Is.
func (c ErrorClass) Error() string {
	return "mnemic: an error of class " + c.String()
}

// Retryable reports whether a transaction that failed with an error of this class may run again: exactly Transient,
// Conflict and ResourcePressure, decided by the class alone (conventions.md#retrying-transactions).
func (c ErrorClass) Retryable() bool {
	return c == ClassTransient || c == ClassConflict || c == ClassResourcePressure
}

// SessionState is the byte every terminal answer carries: what the session holds once its request settled
// (requests.md#session-state).
type SessionState uint8

// The session-state bits.
const (
	SessionTransaction       SessionState = 0x01
	SessionJoinedTransaction SessionState = 0x02
	SessionMigration         SessionState = 0x04
	SessionSettings          SessionState = 0x08
	SessionSubscriptions     SessionState = 0x10
)

// String names the bits that are set, such as "Transaction|Settings", or "None".
func (s SessionState) String() string {
	if s == 0 {
		return "None"
	}
	names := []string{"Transaction", "JoinedTransaction", "Migration", "Settings", "Subscriptions"}
	var parts []string
	for i, name := range names {
		if s&(1<<i) != 0 {
			parts = append(parts, name)
		}
	}
	if rest := s &^ 0x1F; rest != 0 {
		parts = append(parts, fmt.Sprintf("0x%02x", uint8(rest)))
	}
	return strings.Join(parts, "|")
}

// ServerError is a failure the server reported: an Error frame answering a request, or the SessionTerminated or
// SessionEnded notice that failed it. A client decides what to do from Class and Code, never from Message.
type ServerError struct {
	// Class is the error's class.
	Class ErrorClass
	// Code is the stable code, such as "UNIQUE_VIOLATION".
	Code string
	// Message is for people.
	Message string
	// Reason is why a server plugin ended the session, a stable code such as MAINTENANCE, on the error of a SessionEnded
	// notice, and empty on any other.
	Reason string
	// SessionState is what the session held once the request settled, when HasSessionState is set; a SessionTerminated,
	// SessionEnded or SubscriptionEnded notice carries none.
	SessionState    SessionState
	HasSessionState bool
	// OutcomeUnknown is set when the failure left a commit in doubt: the commit of the transaction TxID may have taken
	// effect (requests.md#unknown-commit-outcomes), so nothing runs the work again.
	OutcomeUnknown bool
	// TxID is the transaction whose commit is in doubt, when OutcomeUnknown is set.
	TxID UUID
	// Cancelled is set on the error a cancelled statement's *mnemic.CanceledError holds: it is what stopped the statement
	// its caller had cancelled, so nothing runs the work again, whatever its class.
	Cancelled bool
	// BatchSaved is set on the error a *mnemic.BatchError holds when something of the batch was saved before it, by a COMMIT
	// among its statements or by a statement that committed by itself, so nothing runs the batch again, whatever its class.
	BatchSaved bool
}

// Error renders the class, the code and the message.
func (e *ServerError) Error() string {
	return "mnemic: " + e.Class.String() + "/" + e.Code + ": " + e.Message
}

// Is reports whether target is the error's class, so errors.Is(err, ClassConflict) tests a class.
func (e *ServerError) Is(target error) bool {
	class, ok := target.(ErrorClass)
	return ok && class == e.Class
}

// Retryable reports whether a transaction that failed with the error may run again: when its class is one a retry may
// cure, and never when the error left a commit in doubt, whatever its class, since running the work again could apply it
// twice, nor when it answered a statement its caller had cancelled or stopped a batch of which something is saved.
func (e *ServerError) Retryable() bool {
	return !e.OutcomeUnknown && !e.Cancelled && !e.BatchSaved && e.Class.Retryable()
}

// AnswersCancellation reports whether the error, answering a statement its caller cancelled, is that cancellation
// (requests.md#cancellation, conventions.md#cancellation): one of class Cancellation, and the retryable answer of a
// drain or a catalog publication that stopped the statement as its caller cancelled it, or of the end of a session a
// server plugin ended, which left no outcome of its own either. An error that leaves a commit in doubt never is, since a cancellation says that nothing took effect.
func (e *ServerError) AnswersCancellation() bool {
	if e.OutcomeUnknown || e.Code == "COMMIT_OUTCOME_UNKNOWN" {
		return false
	}
	switch e.Code {
	case "STATEMENT_DRAINED", "CATALOG_PUBLICATION_RETRY", "SESSION_ENDED":
		return true
	}
	return e.Class == ClassCancellation
}

// FaultCategory names the rule a server frame broke, in the conformance kit's terms (conformance.md#outcomes).
type FaultCategory uint8

// The fault categories.
const (
	FaultBody FaultCategory = iota
	FaultFraming
	FaultOpcode
	FaultCorrelation
	FaultOrder
	FaultGrammar
)

var faultCategoryNames = [...]string{"body", "framing", "opcode", "correlation", "order", "grammar"}

// String is the category's name in the kit, such as "grammar".
func (c FaultCategory) String() string {
	if int(c) < len(faultCategoryNames) {
		return faultCategoryNames[c]
	}
	return fmt.Sprintf("FaultCategory(%d)", uint8(c))
}

// RequestOutcome says what is known about a request that failed without its answer.
type RequestOutcome uint8

// The outcomes of a request that failed without its answer.
const (
	// OutcomeNone marks an error that is not the failure of one request, such as the fault of a connection itself.
	OutcomeNone RequestOutcome = iota
	// OutcomeNotSent is a request the client never wrote, which therefore had no effect.
	OutcomeNotSent
	// OutcomeUnknown is a request the client wrote whose answer never arrived: a write it carried may have committed.
	OutcomeUnknown
)

// String names the outcome.
func (o RequestOutcome) String() string {
	switch o {
	case OutcomeNotSent:
		return "not sent"
	case OutcomeUnknown:
		return "unknown"
	default:
		return "none"
	}
}

// ProtocolError is a server frame that broke the protocol, which faults its connection: the connection stops reading,
// fails every request still awaiting its answer and is never reused.
type ProtocolError struct {
	// Category is the rule the frame broke.
	Category FaultCategory
	// Message says which frame and which field.
	Message string
	// Outcome is set on the copy each failed request receives.
	Outcome RequestOutcome
	// Err is the connection's fault, on the copy each failed request receives.
	Err error
}

// Error renders the category and the message, and a request's outcome when the error failed one.
func (e *ProtocolError) Error() string {
	text := "mnemic: protocol fault (" + e.Category.String() + "): " + e.Message
	if e.Outcome != OutcomeNone {
		text += " (the request's outcome is " + e.Outcome.String() + ")"
	}
	return text
}

// Unwrap returns the connection's fault on a request's copy.
func (e *ProtocolError) Unwrap() error {
	return e.Err
}

// ConnectionError is a failure of the transport, the end of the server's stream or a connection the client closed,
// with what is known of the request it failed.
type ConnectionError struct {
	// Message says what happened.
	Message string
	// Outcome says whether the request it failed was written.
	Outcome RequestOutcome
	// Err is the cause, such as the socket's error.
	Err error
}

// Error renders the message, the outcome and the cause.
func (e *ConnectionError) Error() string {
	text := "mnemic: " + e.Message
	if e.Outcome != OutcomeNone {
		text += " (the request's outcome is " + e.Outcome.String() + ")"
	}
	if e.Err != nil {
		text += ": " + e.Err.Error()
	}
	return text
}

// Unwrap returns the cause.
func (e *ConnectionError) Unwrap() error {
	return e.Err
}

// RefusedError is a request the client refused before writing it on a connection that had not ended: a frame longer
// than the limit in force, a statement before any Connect succeeded, or a request once the connection used every
// request identifier. Nothing of it reached the server, and the connection is as it was, taking the next request
// unless it used every identifier; a request refused because the connection had ended fails with that end instead, a
// *ConnectionError, a *ProtocolError or the SessionTerminated or SessionEnded *ServerError (conventions.md#retrying-transactions).
type RefusedError struct {
	// Message says why the request was refused.
	Message string
	// Err is the detail, such as the frame's length.
	Err error
}

// Error renders the message and the detail.
func (e *RefusedError) Error() string {
	text := "mnemic: " + e.Message
	if e.Err != nil {
		text += ": " + e.Err.Error()
	}
	return text
}

// Unwrap returns the detail.
func (e *RefusedError) Unwrap() error {
	return e.Err
}

// faultf is the protocol error of a malformed frame.
func faultf(category FaultCategory, format string, args ...any) *ProtocolError {
	return &ProtocolError{Category: category, Message: fmt.Sprintf(format, args...)}
}
