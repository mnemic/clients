// SPDX-License-Identifier: Apache-2.0

package group

import "mnemic.io/go/protocol"

// Work is what an attempt ran (server-groups.md#what-is-sent-again).
type Work uint8

// What an attempt runs.
const (
	// Pinned is work on a lease, in a transaction begun by hand or on a single connection.
	Pinned Work = iota
	// Statement is a statement that is not a declared read, or a batch.
	Statement
	DeclaredRead
	// Transaction is a transaction function.
	Transaction
)

// End is how an attempt ended.
type End uint8

// How an attempt ends.
const (
	// NotWritten is an attempt of which no byte was written, NotRun one that a SessionEnded or SessionTerminated failed,
	// Answered one that got an error, and Lost one whose answer never came.
	NotWritten End = iota
	NotRun
	Answered
	Lost
)

// Outcome is whether an error says that anything may have taken effect.
type Outcome uint8

// What an error says of its outcome.
const (
	Unsaid Outcome = iota
	NothingWritten
	InDoubt
)

// Attempt is what is known of an attempt that ended.
type Attempt struct {
	End     End
	Class   protocol.ErrorClass
	Outcome Outcome
	// RefusedUser says that a server that only reads refused the user, Rows that the application was handed a row, and
	// CommitWritten that the transaction's COMMIT was written.
	RefusedUser, Rows, CommitWritten bool
}

// Next is what follows an attempt that ended.
type Next uint8

// What follows.
const (
	// Fail ends the work with the attempt's error, and Unknown with an outcome that is not known.
	Fail Next = iota
	Unknown
	// Again sends it again after a conflict or a lack of resources, ServerChanged since its server changed or went away,
	// and Uncounted since nothing of it was written. OnWritable sends it once to the server that takes writes, whose
	// answer is final.
	Again
	ServerChanged
	Uncounted
	OnWritable
	// Settle asks what became of the transaction.
	Settle
	// Return, of a settled transaction, ends the work well, and Ask asks once more after a pause.
	Return
	Ask
)

// After is what follows an attempt at the work that ended so.
func (w Work) After(e Attempt) Next {
	switch {
	case w == Pinned:
		return Fail
	case e.End == NotWritten || e.End == NotRun:
		if e.Rows && w != Transaction {
			return Fail
		}
		if e.End == NotWritten {
			return Uncounted
		}
		return ServerChanged
	}
	transient := e.Class == protocol.ClassTransient
	switch w {
	case Statement:
		switch {
		case e.End == Lost || e.Outcome == InDoubt:
			return Unknown
		case e.Outcome == NothingWritten && transient && !e.Rows:
			return ServerChanged
		}
	case DeclaredRead:
		switch {
		case e.Rows:
		case e.End == Lost:
			return ServerChanged
		case e.RefusedUser:
			return OnWritable
		case e.Outcome != InDoubt && transient:
			return ServerChanged
		}
	case Transaction:
		switch {
		case e.End == Lost && !e.CommitWritten:
			return ServerChanged
		case e.End == Lost || e.Outcome == InDoubt || (e.Outcome == Unsaid && e.CommitWritten):
			return Settle
		case transient:
			return ServerChanged
		case KeepsServer(e.Class):
			return Again
		}
	}
	return Fail
}

// KeepsServer reports whether a server does not count as one the work failed on after an error of the class, which says
// nothing about the server.
func KeepsServer(class protocol.ErrorClass) bool {
	return class == protocol.ClassConflict || class == protocol.ClassResourcePressure
}

// SettledBy is what follows when a server answered what became of a transaction with a word.
func SettledBy(answer string) Next {
	switch answer {
	case "committed":
		return Return
	case "not-committed":
		return ServerChanged
	case "running":
		return Ask
	}
	return Unknown
}

// SettledWithout is what follows when the question got no such answer: it was lost, or refused with an error of class.
func SettledWithout(lost bool, class protocol.ErrorClass) Next {
	if lost || class == protocol.ClassTransient {
		return Ask
	}
	return Unknown
}
