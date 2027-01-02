// SPDX-License-Identifier: Apache-2.0

package protocol

import (
	"encoding/binary"
	"fmt"
	"math"
	"slices"
	"strings"
	"time"
	"unicode/utf8"
)

// ProtocolVersion is the one version of the protocol (connection.md#protocol-version).
const ProtocolVersion = 1

// MaxPingEcho is how many bytes of a Ping's payload its Pong echoes.
const MaxPingEcho = 64

// Page asks for rows [Offset, Offset+Limit) of a statement's result.
type Page struct {
	// Offset is the page's first row, 0 to 2,147,483,647.
	Offset int32
	// Limit is the number of rows, 1 to 2,147,483,647.
	Limit int32
}

// RequestOptions say how a statement is answered and which transaction it commits in (requests.md#flags); none changes
// what it computes.
type RequestOptions struct {
	// IncludeTotalCount asks the ResultEnd to carry the number of rows the statement returns.
	IncludeTotalCount bool
	// ReadSources asks the result schema to carry the read sources of its columns.
	ReadSources bool
	// Page asks for one page of the result.
	Page *Page
	// ReportCommitOutcome asks an Error answering the statement to say whether its failure left a commit of the
	// statement in doubt, and to name that commit's transaction (requests.md#unknown-commit-outcomes), which the error's
	// OutcomeUnknown and TxID then hold. A server of the 1.0 releases refuses the statement as malformed, so set it only
	// for a server known to take it.
	ReportCommitOutcome bool
	// TxID names the transaction the statement commits in on its own, so the program knows it before the commit
	// (requests.md#named-transactions); nil names none. The server refuses it, and ends what the session holds, inside a
	// transaction or a migration, and a server of the 1.0 releases refuses it as malformed. It identifies the commit and
	// deduplicates nothing.
	TxID *UUID
	// Read declares that the statement only reads, and says how old its data may be; nil declares nothing. The server
	// refuses a statement that writes, one inside a transaction or a migration, and one that also names a transaction. A
	// server that told of no group may refuse it as malformed, so set it only for one that did.
	Read *DeclaredRead
}

// NoPosition is the MinPosition of a declared read that asks for none.
const NoPosition int64 = -1

// MaxStalenessMs is the largest MaxStalenessMs of a declared read, one hour.
const MaxStalenessMs = 3_600_000

// DeclaredRead is how old the data of a statement that only reads may be (server-groups.md#declared-reads).
type DeclaredRead struct {
	// MaxStalenessMs is how many milliseconds the data may be behind, 0 to MaxStalenessMs; 0 asks for current data.
	MaxStalenessMs uint32
	// MinPosition is the position the data must have reached, 0 or more, or NoPosition.
	MinPosition int64
}

// Flags is the flags byte of an ExecuteMql carrying these options.
func (o RequestOptions) Flags() uint8 {
	var flags uint8
	if o.IncludeTotalCount {
		flags |= 0x01
	}
	if o.ReadSources {
		flags |= 0x02
	}
	if o.Page != nil {
		flags |= 0x04
	}
	if o.ReportCommitOutcome {
		flags |= 0x08
	}
	if o.TxID != nil {
		flags |= 0x10
	}
	if o.Read != nil {
		flags |= 0x20
	}
	return flags
}

// ExecuteMql is one statement: its text, its parameters and its request options.
type ExecuteMql struct {
	MQL     string
	Params  []Parameter
	Options RequestOptions
}

func appendRequestID(b []byte, id uint32) []byte {
	return binary.LittleEndian.AppendUint32(b, id)
}

func appendText16(b []byte, text, what string) ([]byte, error) {
	if !utf8.ValidString(text) {
		return nil, fmt.Errorf("mnemic: %s is not strict UTF-8", what)
	}
	if len(text) > math.MaxUint16 {
		return nil, fmt.Errorf("mnemic: %s is %d bytes of UTF-8, more than the 65,535 its length allows", what, len(text))
	}
	b = binary.LittleEndian.AppendUint16(b, uint16(len(text)))
	return append(b, text...), nil
}

// executeBody is an ExecuteMql's body: the identifier, the flags, the page, the transaction, the bounds of a declared
// read, the text and the parameters.
func executeBody(id uint32, req ExecuteMql) ([]byte, error) {
	if !utf8.ValidString(req.MQL) {
		return nil, fmt.Errorf("mnemic: the statement's text is not strict UTF-8")
	}
	if len(req.MQL) > math.MaxInt32 {
		return nil, fmt.Errorf("mnemic: the statement's text is longer than its 32-bit length holds")
	}
	b := appendRequestID(make([]byte, 0, 16+len(req.MQL)+16*len(req.Params)), id)
	b = append(b, req.Options.Flags())
	if page := req.Options.Page; page != nil {
		if page.Offset < 0 {
			return nil, fmt.Errorf("mnemic: a page's offset lies from 0 to 2147483647, not %d", page.Offset)
		}
		if page.Limit < 1 {
			return nil, fmt.Errorf("mnemic: a page's limit lies from 1 to 2147483647, not %d", page.Limit)
		}
		b = binary.LittleEndian.AppendUint32(b, uint32(page.Offset))
		b = binary.LittleEndian.AppendUint32(b, uint32(page.Limit))
	}
	if tx := req.Options.TxID; tx != nil {
		if *tx == (UUID{}) {
			return nil, fmt.Errorf("mnemic: the transaction a statement names is not the all-zero identifier")
		}
		b = append(b, tx[:]...)
	}
	if read := req.Options.Read; read != nil {
		if req.Options.TxID != nil {
			return nil, fmt.Errorf("mnemic: a statement declared as a read commits nothing, so it names no transaction")
		}
		if read.MaxStalenessMs > MaxStalenessMs {
			return nil, fmt.Errorf("mnemic: a declared read's staleness lies from 0 to %d milliseconds, not %d", MaxStalenessMs, read.MaxStalenessMs)
		}
		if read.MinPosition < NoPosition {
			return nil, fmt.Errorf("mnemic: a declared read's position is 0 or more, or -1 for none, not %d", read.MinPosition)
		}
		b = binary.LittleEndian.AppendUint32(b, read.MaxStalenessMs)
		b = binary.LittleEndian.AppendUint64(b, uint64(read.MinPosition))
	}
	b = binary.LittleEndian.AppendUint32(b, uint32(len(req.MQL)))
	b = append(b, req.MQL...)
	return appendParameters(b, req.Params)
}

// AppendExecuteMql appends a whole ExecuteMql frame.
func AppendExecuteMql(dst []byte, id uint32, req ExecuteMql) ([]byte, error) {
	body, err := executeBody(id, req)
	if err != nil {
		return nil, err
	}
	return AppendFrame(dst, OpExecuteMql, body), nil
}

// AppendResetSession appends a whole ResetSession frame.
func AppendResetSession(dst []byte, id uint32) []byte {
	return AppendFrame(dst, OpResetSession, appendRequestID(nil, id))
}

// AppendCancelRequest appends a whole CancelRequest frame naming the ExecuteMql to cancel.
func AppendCancelRequest(dst []byte, target uint32) []byte {
	return AppendFrame(dst, OpCancelRequest, appendRequestID(nil, target))
}

// AppendPing appends a whole Ping frame with an opaque payload.
func AppendPing(dst []byte, payload []byte) []byte {
	return AppendFrame(dst, OpPing, payload)
}

// ConnectOk is the Ok frame answering a successful Connect.
type ConnectOk struct {
	RequestID       uint32
	SchemaLevel     int32
	ProtocolVersion uint16
	ServerVersion   string
	// ServerGroup is the report of the server's group, or nil when the server told of none.
	ServerGroup *GroupReport
}

// ResetOk is the Ok frame answering a successful ResetSession.
type ResetOk struct {
	RequestID   uint32
	SchemaLevel int32
}

// ErrorFrame is an Error frame: a request failed or was refused.
type ErrorFrame struct {
	RequestID    uint32
	SessionState SessionState
	Message      string
	Class        ErrorClass
	Code         string
	// HasOutcome is set when the Error says whether a commit is in doubt, as one answering a request with
	// ReportCommitOutcome does; OutcomeUnknown then says that the commit of the transaction TxID may have taken effect.
	HasOutcome     bool
	OutcomeUnknown bool
	TxID           UUID
}

// Err is the frame as a *ServerError.
func (f ErrorFrame) Err() *ServerError {
	return &ServerError{Class: f.Class, Code: f.Code, Message: f.Message, SessionState: f.SessionState, HasSessionState: true,
		OutcomeUnknown: f.OutcomeUnknown, TxID: f.TxID}
}

// ResultEnd ends an answer with rows.
type ResultEnd struct {
	RequestID    uint32
	SessionState SessionState
	// StatementOutcome is false for the rows of a query and true for the rows of a statement that ran to completion,
	// such as a write's RETURNING, which are its outcome even when the request was cancelled.
	StatementOutcome bool
	// TotalCount is the statement's row count when the request asked for it, and -1 otherwise.
	TotalCount int64
}

// ResultKind is what an MqlOk reports.
type ResultKind uint8

// The result kinds.
const (
	// ResultAffected is a count of the documents a statement changed, which may be zero.
	ResultAffected ResultKind = 1
	// ResultDone is done, with no count.
	ResultDone ResultKind = 2
)

// SubscriptionKind is what a subscription receives, as the MqlOk answering its SUBSCRIBE names it (push.md).
type SubscriptionKind uint8

// The subscription kinds.
const (
	SubscriptionChange     SubscriptionKind = 1
	SubscriptionDependency SubscriptionKind = 2
	SubscriptionPlugin     SubscriptionKind = 3
)

// String names the kind.
func (k SubscriptionKind) String() string {
	switch k {
	case SubscriptionChange:
		return "change"
	case SubscriptionDependency:
		return "dependency"
	case SubscriptionPlugin:
		return "plugin"
	}
	return fmt.Sprintf("SubscriptionKind(%d)", uint8(k))
}

// MqlOk answers a statement that returns no rows.
type MqlOk struct {
	RequestID     uint32
	SessionState  SessionState
	Kind          ResultKind
	AffectedCount int64
	Message       string
	// TxID names the transaction BEGIN TRANSACTION began or JOIN TRANSACTION joined.
	TxID    UUID
	HasTxID bool
	// SubscriptionID names the subscription SUBSCRIBE made, with its kind; empty when the frame names none.
	SubscriptionID   string
	SubscriptionKind SubscriptionKind
}

// Pong answers a Ping, echoing its payload's first 64 bytes.
type Pong struct {
	Echo []byte
}

// Key is a document's primary key in a change notification: its type and its value.
type Key struct {
	Type  Type
	Value any
}

// ChangeType is the kind of change a change notification reports.
type ChangeType string

// The change types, by their exact names.
const (
	ChangeInsert           ChangeType = "Insert"
	ChangeUpdate           ChangeType = "Update"
	ChangeDelete           ChangeType = "Delete"
	ChangeTemporalEnd      ChangeType = "TemporalEnd"
	ChangeInsertVersion    ChangeType = "InsertVersion"
	ChangeVersionActivated ChangeType = "VersionActivated"
	ChangeVersionExpired   ChangeType = "VersionExpired"
	ChangeSeal             ChangeType = "Seal"
	ChangeUnseal           ChangeType = "Unseal"
)

func isChangeType(name string) bool {
	switch ChangeType(name) {
	case ChangeInsert, ChangeUpdate, ChangeDelete, ChangeTemporalEnd, ChangeInsertVersion, ChangeVersionActivated,
		ChangeVersionExpired, ChangeSeal, ChangeUnseal:
		return true
	}
	return false
}

// ChangeNotification reports one committed change to a document a subscription watches: its key, never its contents.
type ChangeNotification struct {
	SubscriptionID string
	Collection     string
	Key            Key
	ChangeType     ChangeType
	// Timestamp is the commit's instant, or the temporal boundary's, in ticks since 0001-01-01T00:00:00Z.
	Timestamp int64
	// HasSource is set for a dependency subscription's push, naming the referenced document whose change reached it.
	HasSource        bool
	SourceCollection string
	SourceKey        Key
}

// Time is the notification's instant as a time.Time in UTC.
func (n ChangeNotification) Time() time.Time {
	return timeOf(n.Timestamp, 0)
}

// SchemaChanged reports that a committed migration raised the bound database's schema level.
type SchemaChanged struct {
	SchemaLevel int32
}

// PluginNotification carries an event a plugin emitted on a channel a plugin subscription watches.
type PluginNotification struct {
	SubscriptionID string
	PluginID       UUID
	Channel        string
	Payload        []byte
}

// SubscriptionEnded reports that the server ended a change subscription while the session continues.
type SubscriptionEnded struct {
	SubscriptionID string
	Message        string
	Class          ErrorClass
	Code           string
}

// Err is the frame as a *ServerError.
func (f SubscriptionEnded) Err() *ServerError {
	return &ServerError{Class: f.Class, Code: f.Code, Message: f.Message}
}

// SessionTerminated is the last frame of a connection whose session the server ended.
type SessionTerminated struct {
	Message string
	Class   ErrorClass
	Code    string
}

// Err is the frame as a *ServerError.
func (f SessionTerminated) Err() *ServerError {
	return &ServerError{Class: f.Class, Code: f.Code, Message: f.Message}
}

// Annotation is a value a server plugin set on the answer to a statement: its name, the plugin's namespace, a dot and a
// name of the plugin's own, and its value, a string, an int64 or a bool. The protocol gives no name a meaning.
type Annotation struct {
	Name  string
	Value any
}

// The limits of a StatementAnnotations (requests.md#statementannotations).
const (
	maxAnnotations          = 16
	maxAnnotationsBody      = 4096
	maxAnnotationNamePart   = 63
	maxAnnotationTextLength = 256
)

// StatementAnnotations carries the values server plugins set on the answer to a statement, in the order each name was
// first set; it comes at most once for a statement, right before its answer's terminal frame, and ends nothing.
type StatementAnnotations struct {
	RequestID uint32
	Values    []Annotation
}

// SessionEnded is the last frame of a connection whose session a server plugin ended for a reason of its own, once the
// session ran no request and held no transaction or migration (push.md#sessionended). None of the requests it fails ran.
type SessionEnded struct {
	// Reason is the plugin's reason, a stable code such as MAINTENANCE.
	Reason  string
	Message string
	Class   ErrorClass
	Code    string
}

// Err is the frame as a *ServerError.
func (f SessionEnded) Err() *ServerError {
	return &ServerError{Class: f.Class, Code: f.Code, Message: f.Message, Reason: f.Reason}
}

func parseSessionState(r *reader) SessionState {
	v := r.u8("the session state")
	if v&^0x1F != 0 || bitsSet(v&0x07) > 1 {
		r.failf("0x%02x is no session state", v)
	}
	return SessionState(v)
}

func bitsSet(v uint8) int {
	n := 0
	for ; v != 0; v &= v - 1 {
		n++
	}
	return n
}

func subscriptionID(r *reader) string {
	n := r.u16("the subscription identifier's length")
	if r.ok() && (n < 1 || n > 255) {
		r.failf("a subscription identifier is %d bytes, outside 1 to 255", n)
		return ""
	}
	return r.text(int(n), "the subscription identifier")
}

func errorClass(r *reader) ErrorClass {
	v := r.u8("the error class")
	if v > uint8(ClassInternal) {
		r.failf("%d is no error class", v)
	}
	return ErrorClass(v)
}

func errorCode(r *reader) string {
	n := r.u8("the error code's length")
	if r.ok() && n == 0 {
		r.failf("its error code is empty")
		return ""
	}
	return r.text(int(n), "the error code")
}

// ParseConnectOk parses the body of an Ok frame answering a Connect, with the report behind it when it carries one.
func ParseConnectOk(body []byte) (ConnectOk, error) {
	r := newReader(body, "a Connect-Ok")
	f := ConnectOk{RequestID: r.u32("the request identifier"), SchemaLevel: r.i32("the schema level")}
	if f.SchemaLevel < 0 {
		r.failf("it reports the negative schema level %d", f.SchemaLevel)
	}
	f.ProtocolVersion = r.u16("the protocol version")
	if r.ok() && f.ProtocolVersion != ProtocolVersion {
		r.failf("it reports protocol version %d; this client speaks only version 1", f.ProtocolVersion)
	}
	f.ServerVersion = r.textU16("the server version")
	if r.ok() && r.remaining() > 0 {
		report := groupReport(r)
		f.ServerGroup = &report
	}
	r.finish()
	if r.ok() && IsBlank(f.ServerVersion) {
		r.failf("its server version is empty or white space")
	}
	return f, r.result()
}

// ParseResetOk parses the body of an Ok frame answering a ResetSession.
func ParseResetOk(body []byte) (ResetOk, error) {
	r := newReader(body, "a Reset-Ok")
	f := ResetOk{RequestID: r.u32("the request identifier"), SchemaLevel: r.i32("the schema level")}
	if f.SchemaLevel < 0 {
		r.failf("it reports the negative schema level %d", f.SchemaLevel)
	}
	r.finish()
	return f, r.result()
}

// ParseError parses the body of an Error frame answering a request that did not ask for its commit outcome.
func ParseError(body []byte) (ErrorFrame, error) {
	return parseError(body, false)
}

// ParseErrorWithOutcome parses the body of an Error frame answering a request that asked for its commit outcome, which
// ends with that outcome (requests.md#unknown-commit-outcomes). One that ends after its code, whatever the code, is the
// answer of a server that does not know the flag or had not read the request, and names no transaction.
func ParseErrorWithOutcome(body []byte) (ErrorFrame, error) {
	return parseError(body, true)
}

func parseError(body []byte, asked bool) (ErrorFrame, error) {
	r := newReader(body, "an Error")
	f := ErrorFrame{RequestID: r.u32("the request identifier")}
	f.SessionState = parseSessionState(r)
	f.Message = r.textU16("the message")
	f.Class = errorClass(r)
	f.Code = errorCode(r)
	if asked && r.ok() && r.remaining() > 0 {
		f.HasOutcome = true
		if f.OutcomeUnknown = r.marker("the commit outcome"); f.OutcomeUnknown {
			f.TxID = r.nonzeroGUID("the transaction identifier")
		}
	}
	r.finish()
	return f, r.result()
}

// ParseResultEnd parses the body of a ResultEnd frame.
func ParseResultEnd(body []byte) (ResultEnd, error) {
	r := newReader(body, "a ResultEnd")
	f := ResultEnd{RequestID: r.u32("the request identifier")}
	f.SessionState = parseSessionState(r)
	outcome := r.u8("the statement outcome")
	if outcome > 1 {
		r.failf("it has the statement outcome %d", outcome)
	}
	f.StatementOutcome = outcome == 1
	f.TotalCount = r.i64("the total count")
	if f.TotalCount < -1 {
		r.failf("it has the total count %d", f.TotalCount)
	}
	r.finish()
	return f, r.result()
}

// ParseMqlOk parses the body of an MqlOk frame.
func ParseMqlOk(body []byte) (MqlOk, error) {
	r := newReader(body, "an MqlOk")
	f := MqlOk{RequestID: r.u32("the request identifier")}
	f.SessionState = parseSessionState(r)
	kind := r.u8("the result kind")
	if r.ok() && kind != uint8(ResultAffected) && kind != uint8(ResultDone) {
		r.failf("it has the result kind %d", kind)
	}
	f.Kind = ResultKind(kind)
	f.AffectedCount = r.i64("the affected count")
	if f.AffectedCount < 0 {
		r.failf("it has the negative affected count %d", f.AffectedCount)
	}
	if r.ok() && f.Kind == ResultDone && f.AffectedCount != 0 {
		r.failf("it is of kind done with a nonzero count")
	}
	f.Message = r.textU16("the message")
	if r.marker("the transaction marker") {
		f.HasTxID = true
		f.TxID = r.guid("the transaction identifier")
	}
	if r.marker("the subscription marker") {
		f.SubscriptionID = subscriptionID(r)
		kind := r.u8("the subscription kind")
		if r.ok() && (kind < 1 || kind > 3) {
			r.failf("it names the subscription kind %d, which is none of 1, 2 and 3", kind)
		}
		f.SubscriptionKind = SubscriptionKind(kind)
	}
	r.finish()
	return f, r.result()
}

// ParsePong parses the body of a Pong frame, whose echo holds at most 64 bytes.
func ParsePong(body []byte) (Pong, error) {
	if len(body) > MaxPingEcho {
		return Pong{}, faultf(FaultBody, "a Pong echoes %d bytes, more than the 64 the server keeps", len(body))
	}
	return Pong{Echo: append([]byte{}, body...)}, nil
}

func documentKey(r *reader, what string) Key {
	tag := Tag(r.u8(what + "'s tag"))
	switch tag {
	case TagInt8, TagInt16, TagInt32, TagInt64, TagGUID, TagString, TagBytes:
	default:
		if r.ok() {
			r.failf("%s has the tag %d, which names no primary-key type", what, tag)
		}
		return Key{}
	}
	return Key{Type: tag.Type(), Value: decodeValue(tag, r)}
}

// ParseChangeNotification parses the body of a ChangeNotification frame.
func ParseChangeNotification(body []byte) (ChangeNotification, error) {
	r := newReader(body, "a ChangeNotification")
	f := ChangeNotification{SubscriptionID: subscriptionID(r)}
	f.Collection = r.textU16("the collection")
	f.Key = documentKey(r, "the document key")
	change := r.textU16("the change type")
	if r.ok() && !isChangeType(change) {
		r.failf("%q is no change type", change)
	}
	f.ChangeType = ChangeType(change)
	f.Timestamp = r.i64("the timestamp")
	if r.ok() && (f.Timestamp < 0 || f.Timestamp > MaxTicks) {
		r.failf("its timestamp %d lies outside 0 to %d ticks", f.Timestamp, int64(MaxTicks))
	}
	if r.marker("the source marker") {
		f.HasSource = true
		f.SourceCollection = r.textU16("the source collection")
		f.SourceKey = documentKey(r, "the source key")
	}
	r.finish()
	return f, r.result()
}

// ParseSchemaChanged parses the body of a SchemaChanged frame.
func ParseSchemaChanged(body []byte) (SchemaChanged, error) {
	r := newReader(body, "a SchemaChanged")
	f := SchemaChanged{SchemaLevel: r.i32("the schema level")}
	if f.SchemaLevel < 0 {
		r.failf("it reports the negative schema level %d", f.SchemaLevel)
	}
	r.finish()
	return f, r.result()
}

// ParsePluginNotification parses the body of a PluginNotification frame.
func ParsePluginNotification(body []byte) (PluginNotification, error) {
	r := newReader(body, "a PluginNotification")
	f := PluginNotification{SubscriptionID: subscriptionID(r)}
	f.PluginID = r.guid("the plugin identity")
	f.Channel = r.textU16("the channel")
	if payload := r.take(r.lengthI32("the payload's length"), "the payload"); payload != nil {
		f.Payload = append([]byte{}, payload...)
	}
	r.finish()
	return f, r.result()
}

// ParseSubscriptionEnded parses the body of a SubscriptionEnded frame, which only ever carries User/COLLECTION_NOT_FOUND.
func ParseSubscriptionEnded(body []byte) (SubscriptionEnded, error) {
	r := newReader(body, "a SubscriptionEnded")
	f := SubscriptionEnded{SubscriptionID: subscriptionID(r)}
	f.Message = r.textU16("the message")
	f.Class = errorClass(r)
	f.Code = errorCode(r)
	r.finish()
	if r.ok() && (f.Class != ClassUser || f.Code != "COLLECTION_NOT_FOUND") {
		r.failf("it carries %s/%s, not User/COLLECTION_NOT_FOUND", f.Class, f.Code)
	}
	return f, r.result()
}

// ParseSessionTerminated parses the body of a SessionTerminated frame, which only ever carries
// Cancellation/SESSION_TERMINATED.
func ParseSessionTerminated(body []byte) (SessionTerminated, error) {
	r := newReader(body, "a SessionTerminated")
	f := SessionTerminated{Message: r.textU16("the message")}
	f.Class = errorClass(r)
	f.Code = errorCode(r)
	r.finish()
	if r.ok() && (f.Class != ClassCancellation || f.Code != "SESSION_TERMINATED") {
		r.failf("it carries %s/%s, not Cancellation/SESSION_TERMINATED", f.Class, f.Code)
	}
	return f, r.result()
}

// ParseSessionEnded parses the body of a SessionEnded frame, which only ever carries Transient/SESSION_ENDED, and whose
// reason is 1 to 64 of the letters A to Z, the digits and _, starting with a letter.
func ParseSessionEnded(body []byte) (SessionEnded, error) {
	r := newReader(body, "a SessionEnded")
	n := r.u8("the reason's length")
	if n < 1 || n > 64 {
		r.failf("its reason is %d bytes, outside 1 to 64", n)
	}
	f := SessionEnded{Reason: reasonCode(r, int(n)), Message: r.textU16("the message")}
	f.Class = errorClass(r)
	f.Code = errorCode(r)
	r.finish()
	if r.ok() && (f.Class != ClassTransient || f.Code != "SESSION_ENDED") {
		r.failf("it carries %s/%s, not Transient/SESSION_ENDED", f.Class, f.Code)
	}
	return f, r.result()
}

// ParseStatementAnnotations parses the body of a StatementAnnotations frame.
func ParseStatementAnnotations(body []byte) (StatementAnnotations, error) {
	r := newReader(body, "a StatementAnnotations")
	if len(body) > maxAnnotationsBody {
		r.failf("its body is %d bytes, more than %d", len(body), maxAnnotationsBody)
	}
	f := StatementAnnotations{RequestID: r.u32("the request identifier")}
	count := int(r.u8("the number of values"))
	if r.ok() && (count < 1 || count > maxAnnotations) {
		r.failf("it carries %d values, outside 1 to %d", count, maxAnnotations)
	}
	for i := 0; i < count && r.ok(); i++ {
		a := Annotation{Name: annotationName(r), Value: annotationValue(r)}
		if r.ok() && slices.ContainsFunc(f.Values, func(other Annotation) bool { return other.Name == a.Name }) {
			r.failf("it names the value %q twice", a.Name)
		}
		f.Values = append(f.Values, a)
	}
	r.finish()
	return f, r.result()
}

// annotationName reads a value's name: two parts joined by one dot, each a lower-case ASCII letter or _ and then such
// letters, digits and _, at most 63 characters.
func annotationName(r *reader) string {
	name := string(r.take(int(r.u8("a value's name length")), "a value's name"))
	if !r.ok() {
		return ""
	}
	parts := strings.Split(name, ".")
	if len(parts) != 2 || !isAnnotationNamePart(parts[0]) || !isAnnotationNamePart(parts[1]) {
		r.failf("the value name %q is not a namespace, a dot and a name", name)
		return ""
	}
	return name
}

func isAnnotationNamePart(part string) bool {
	if part == "" || len(part) > maxAnnotationNamePart {
		return false
	}
	for i := range len(part) {
		c := part[i]
		if letter := c == '_' || ('a' <= c && c <= 'z'); !letter && (i == 0 || c < '0' || c > '9') {
			return false
		}
	}
	return true
}

func annotationValue(r *reader) any {
	switch tag := Tag(r.u8("a value's tag")); tag {
	case TagString:
		n := r.lengthI32("a value's text length")
		if n > maxAnnotationTextLength {
			r.failf("a value's text is %d bytes, more than %d", n, maxAnnotationTextLength)
		}
		return r.text(n, "a value's text")
	case TagInt64:
		return r.i64("a value's integer")
	case TagBool:
		return r.marker("a value's flag")
	default:
		r.failf("a value has the tag %d, which is none of text, integer and flag", tag)
		return nil
	}
}
