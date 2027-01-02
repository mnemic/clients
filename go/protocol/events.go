// SPDX-License-Identifier: Apache-2.0

package protocol

// Event is what a Conn reports, in the order it read the frames: an answer to a request, a push, or the end of the
// connection. The concrete types are the frame types ConnectOk, ResetOk, MqlOk, Pong, ChangeNotification,
// PluginNotification, SubscriptionEnded, SchemaChanged, StatementAnnotations, SessionTerminated and
// SessionEnded, and the types below.
type Event interface {
	isEvent()
}

// SchemaReceived is the ResultSchema that opens an answer with rows.
type SchemaReceived struct {
	RequestID uint32
	Schema    *ResultSchema
}

// RowReceived is one row of an answer, decoded by its schema; Size is the row document's length in bytes.
type RowReceived struct {
	RequestID uint32
	Row       Row
	Size      int
}

// ResultEnded is the ResultEnd that settles an answer with rows. Cancelled is set when the request was cancelled and
// the rows are no statement's outcome, so the cancellation table reports the answer as cancellation; the rows of a
// statement that ran to completion are its result, a cancel or not.
type ResultEnded struct {
	End       ResultEnd
	Cancelled bool
}

// ErrorReceived is the Error that settles a request. Cancelled is set when the request was cancelled and the error
// answers its cancellation (ServerError.AnswersCancellation), which the cancellation table reports as cancellation.
type ErrorReceived struct {
	Frame     ErrorFrame
	Cancelled bool
}

// ConnectRepeated is a Connect the server refused for something it asked for that the server does not know, which the
// client sent again without it, on the same connection and with a new identifier: the answer to RepeatedAs is the
// Connect's (connection.md#features).
type ConnectRepeated struct {
	RequestID  uint32
	RepeatedAs uint32
}

// RequestFailed is a request that will get no answer: its connection faulted, ended, was terminated or was closed,
// or the client withdrew it before writing it. Written says whether it reached the stream.
type RequestFailed struct {
	RequestID uint32
	Err       error
	Written   bool
}

// Faulted is the connection's fault on a malformed server frame; every request awaiting its answer failed with it.
type Faulted struct {
	Err *ProtocolError
}

// StreamEnded is the end of the server's stream at a frame boundary, other than after SessionTerminated or SessionEnded.
type StreamEnded struct{}

// ClientClosed is the client ending its side of the connection on its own, sending nothing more on it, as it does
// after a ResetSession that failed; every request still awaiting its answer failed before it.
type ClientClosed struct {
	Err error
}

// RouteDropped is a subscription the connection stopped routing without a SubscriptionEnded frame. Err is nil when
// the application ended it, by a reset, a rebinding Connect or closing the connection, and otherwise the failure that
// ended the connection: a fault, the end of the stream, SessionTerminated, SessionEnded or a close for a reason.
type RouteDropped struct {
	SubscriptionID string
	Kind           SubscriptionKind
	Err            error
}

func (ConnectOk) isEvent()            {}
func (ResetOk) isEvent()              {}
func (MqlOk) isEvent()                {}
func (Pong) isEvent()                 {}
func (ChangeNotification) isEvent()   {}
func (PluginNotification) isEvent()   {}
func (SubscriptionEnded) isEvent()    {}
func (SchemaChanged) isEvent()        {}
func (SessionTerminated) isEvent()    {}
func (SessionEnded) isEvent()         {}
func (ServerGroup) isEvent()          {}
func (StatementAnnotations) isEvent() {}
func (SchemaReceived) isEvent()       {}
func (RowReceived) isEvent()          {}
func (ResultEnded) isEvent()          {}
func (ErrorReceived) isEvent()        {}
func (RequestFailed) isEvent()        {}
func (ConnectRepeated) isEvent()      {}
func (Faulted) isEvent()              {}
func (StreamEnded) isEvent()          {}
func (ClientClosed) isEvent()         {}
func (RouteDropped) isEvent()         {}
