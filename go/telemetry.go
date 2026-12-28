// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"context"
	"errors"
	"net"
	"runtime/debug"
	"strconv"
	"strings"
	"time"

	"mnemic.io/go/internal/mql"
	"mnemic.io/go/protocol"
)

// Telemetry receives what the client measures, following the database-client semantic conventions as the conventions
// page names them (conventions.md#telemetry). The module mnemic.io/go/otel implements it over OpenTelemetry; a nil
// Telemetry, the default, costs one comparison per statement and records nothing.
type Telemetry interface {
	// StartOperation begins one operation, a statement or a batch, as a child of ctx's span, and returns the call
	// that ends it with its error, nil for success.
	StartOperation(ctx context.Context, op Operation) (end func(err error))
	// Pool begins reporting one pool's connections; stats reads them when an observer asks.
	Pool(pool PoolInfo, stats func() PoolStats) PoolTelemetry
}

// Operation describes one measured operation by the conventions' attributes.
type Operation struct {
	// Name is db.operation.name: the statement's leading keyword as the statement writes it, in its own case, such as
	// FROM or insert, the run of ASCII letters and _ its first word begins with past comments and the white space MQL
	// skips (conventions.md#a-statements-first-word); for a batch of two or more statements BATCH and the keyword
	// every one of them begins with, such as BATCH INSERT, or BATCH alone; BATCH for an empty batch. It is empty for a
	// statement that begins with no word, as one does that begins with a digit or with a no-break space.
	Name string
	// Namespace is db.namespace, the bound database; empty on a server-level connection, where it is absent.
	Namespace string
	// Address and Port are server.address and server.port, the URL's host and port.
	Address string
	Port    int
	// Text is the statement's text, which an implementation records as db.query.text only when the application opts
	// in: a batch's is the text all its statements have, or their texts joined by "; ", and an empty batch's is empty.
	// It holds parameter names, never values.
	Text string
	// Batch is set for a batch of two or more statements or of none, whose size BatchSize is
	// db.operation.batch.size, recorded on the span alone; a batch of one statement is reported as that statement.
	Batch     bool
	BatchSize int
}

// SpanName is the operation's span name, {db.operation.name} {target}, where the target is db.namespace or, on a
// server-level connection, server.address:server.port with an IPv6 address in brackets, such as LIST [::1]:5150: the target alone for a statement without a leading keyword,
// and mnemic for one without either.
func (op Operation) SpanName() string {
	target := op.Namespace
	if target == "" && op.Address != "" {
		// The server as a URL's authority writes it, an IPv6 address in brackets.
		target = net.JoinHostPort(op.Address, strconv.Itoa(op.Port))
	}
	switch {
	case op.Name != "" && target != "":
		return op.Name + " " + target
	case target != "":
		return target
	case op.Name != "":
		return op.Name
	}
	return "mnemic"
}

// PoolInfo names a pool for its metrics: db.client.connection.pool.name, and the db.namespace, server.address and
// server.port of the connections it holds.
type PoolInfo struct {
	Name      string
	Namespace string
	Address   string
	Port      int
}

// PoolTelemetry receives one pool's measurements.
type PoolTelemetry interface {
	// Created records how long a new connection took to open.
	Created(time.Duration)
	// Waited records how long an acquire took to obtain a connection.
	Waited(time.Duration)
	// Used records how long a connection was leased before it was given back.
	Used(time.Duration)
	// TimedOut records an acquire that found no connection within its timeout.
	TimedOut()
	// ServerWaited records how long a call waited until a server fitted it, without opening the connection, for a
	// declared read or for anything else. found is false for one that failed with a *NoServerError.
	ServerWaited(d time.Duration, read, found bool)
	// ServerMoved records a call that went on at another server than its attempt before.
	ServerMoved()
	// WritableServerChanged records that another server took over the writes.
	WritableServerChanged()
	// OutcomeUnknown records a call that failed with an unknown outcome, a *TxOutcomeUnknownError. A lost COMMIT the pool
	// settled is none.
	OutcomeUnknown()
	// Close stops reporting the pool.
	Close()
}

// leadingWord is the word a statement begins with as it writes it (conventions.md#a-statements-first-word): past the
// white space MQL skips, U+0020 and U+0009 to U+000D alone, -- line comments, which a CR or an LF ends, and nested
// /* */ block comments, as internal/mql's scanner skips them like the lexer, an ASCII letter or _ and the ASCII
// letters, digits and _ after it; empty when the statement's first token is no word, as for one that begins with a
// digit or any other white space, such as U+00A0 or U+3000.
func leadingWord(text string) string {
	s := mql.NewScanner(text)
	for {
		token, ok := s.Next()
		switch {
		case !ok:
			return ""
		case token.Kind == mql.LineComment || token.Kind == mql.BlockComment:
			continue
		case token.Kind == mql.Word:
			return text[token.Start:token.End]
		}
		return ""
	}
}

// operationName is the leading keyword of a statement as it writes it, its db.operation.name: the run of ASCII letters
// and _ its leading word begins with, or empty when it begins with no word.
func operationName(text string) string {
	word := leadingWord(text)
	end := strings.IndexFunc(word, func(r rune) bool { return '0' <= r && r <= '9' })
	if end < 0 {
		return word
	}
	return word[:end]
}

// batchOperation names a batch's operation by its statements' texts: BATCH, with the keyword they all begin with when
// there are two or more, and a batch of one as its statement.
func batchOperation(texts []string) (name, text string, batch bool, size int) {
	switch len(texts) {
	case 0:
		return "BATCH", "", true, 0
	case 1:
		return operationName(texts[0]), texts[0], false, 0
	}
	keyword := operationName(texts[0])
	shared := keyword != ""
	text = texts[0]
	for _, t := range texts[1:] {
		shared = shared && operationName(t) == keyword
		if t != texts[0] {
			text = strings.Join(texts, "; ")
		}
	}
	name = "BATCH"
	if shared {
		name += " " + keyword
	}
	return name, text, true, len(texts)
}

// refusal is a statement the client refused before sending it, which error.type reports as Refused.
type refusal struct {
	err error
}

func (r *refusal) Error() string { return r.err.Error() }
func (r *refusal) Unwrap() error { return r.err }

// refused marks err as a refusal, unless it is the end of the connection, which the connection reports: a statement
// refused because the connection had ended keeps that end's error, a *ConnectionError, a *ProtocolError or the
// *Error of the notice that ended the session. A *RefusedError, a request the connection refused for what it is, such as a
// frame over the limit in force, is a refusal.
func refused(err error) error {
	var (
		connection *ConnectionError
		fault      *ProtocolError
	)
	if err == nil || errors.As(err, &connection) || errors.As(err, &fault) || sessionTerminated(err) {
		return err
	}
	return &refusal{err: err}
}

// answered is the server error that names a failure's error.type, the first errors.As finds: one that answered the
// failed request itself, or the SessionTerminated or SessionEnded notice that failed it or every request after it. An error a
// *ConnectionError holds as the cause of the connection's end, such as a refused ResetSession's or a failed
// ROLLBACK's, answered another request, so the end decides as any other end does (conventions.md#telemetry).
func answered(err error) *Error {
	switch e := err.(type) {
	case *Error:
		return e
	case *ConnectionError, *NoServerError:
		return nil
	case interface{ Unwrap() error }:
		return answered(e.Unwrap())
	case interface{ Unwrap() []error }:
		for _, inner := range e.Unwrap() {
			if server := answered(inner); server != nil {
				return server
			}
		}
	}
	return nil
}

// ErrorType is the conventions' error.type of a failure, and db.response.status_code when the server answered
// (conventions.md#telemetry): a server error's class and code, such as "Conflict/TX_CONFLICT_FWW" with the code
// "TX_CONFLICT_FWW", the error a cancelled statement was answered with and the SessionTerminated or SessionEnded notice
// included; otherwise one of the client values Cancelled, for the application's own cancellation, Timeout, for a bound
// of the client's or a deadline of the application's, ConnectionFailed, ProtocolFault, PoolExhausted and Refused, or
// _OTHER. A statement refused because its connection had ended reports that end: the notice after a SessionTerminated or SessionEnded,
// ProtocolFault after a fault, Timeout after a bound or a deadline closed it, and ConnectionFailed after any other end,
// a reset the server refused included; one refused for what it holds, or on a pool, a lease or a transaction the
// application finished, is Refused.
func ErrorType(err error) (errorType, statusCode string) {
	if err == nil {
		return "", ""
	}
	var (
		batch     *BatchError
		canceled  *CanceledError
		fault     *ProtocolError
		exhausted *PoolExhaustedError
		binding   *BindingError
		refusal   *refusal
		unwritten *RefusedError
		conn      *ConnectionError
		unknown   *TxOutcomeUnknownError
		// after is an error that holds what ended an attempt before it, and is not named by that.
		after interface{ errorType() (string, string) }
	)
	switch {
	case errors.As(err, &after):
		return after.errorType()
	case errors.As(err, &unknown) && unknown.Cause != nil:
		// The server answered nothing: the failure is the connection's.
		return ErrorType(unknown.Cause)
	case errors.As(err, &batch):
		return ErrorType(batch.Err)
	case errors.As(err, &canceled):
		switch {
		case canceled.Server != nil:
			return canceled.Server.Class.String() + "/" + canceled.Server.Code, canceled.Server.Code
		case errors.Is(canceled.Cause, context.DeadlineExceeded):
			// The application's own deadline for the request.
			return "Timeout", ""
		}
		return "Cancelled", ""
	}
	if server := answered(err); server != nil {
		return server.Class.String() + "/" + server.Code, server.Code
	}
	switch {
	case errors.Is(err, ErrTimeout):
		return "Timeout", ""
	case errors.As(err, &fault):
		return "ProtocolFault", ""
	case errors.As(err, &conn):
		if errors.Is(conn, context.DeadlineExceeded) {
			// The application's deadline for a request, such as a reset, which closed the connection.
			return "Timeout", ""
		}
		return "ConnectionFailed", ""
	case errors.As(err, &exhausted):
		return "PoolExhausted", ""
	case errors.As(err, &binding), errors.As(err, &refusal), errors.As(err, &unwritten), errors.Is(err, ErrTxDone), errors.Is(err, ErrLeaseReleased),
		errors.Is(err, ErrPoolClosed):
		return "Refused", ""
	}
	return "_OTHER", ""
}

// operation is the conventions' description of an operation on a connection this configuration opens.
func (cfg *Config) operation(name, text string) Operation {
	namespace := cfg.Database
	if protocol.IsBlank(namespace) {
		namespace = ""
	}
	return Operation{Name: name, Namespace: namespace, Address: cfg.Host, Port: cfg.Port, Text: text}
}

// startOperation begins measuring an operation when the configuration has telemetry.
func (cfg *Config) startOperation(ctx context.Context, op Operation) func(error) {
	if cfg.Telemetry == nil {
		return nil
	}
	return cfg.Telemetry.StartOperation(ctx, op)
}

// failedOperation records an operation that failed before any connection was found for it, as a pool's acquire does.
func (cfg *Config) failedOperation(ctx context.Context, op Operation, err error) {
	if end := cfg.startOperation(ctx, op); end != nil {
		end(err)
	}
}

// refuse records a statement the client refused before sending it as an operation of its own, whose error.type is
// Refused (conventions.md#telemetry), and returns the refusal the call reports: err itself when ErrorType already
// names it Refused, as ErrTxDone and ErrLeaseReleased, so a program that compares them still finds them, and err
// marked as a refusal otherwise. Every refusal before sending goes through it: a statement on a released lease or an
// ended transaction, a SUBSCRIBE that is none, and an isolation that is none.
func (cfg *Config) refuse(ctx context.Context, op Operation, err error) error {
	if kind, _ := ErrorType(err); kind != "Refused" {
		err = refused(err)
	}
	cfg.failedOperation(ctx, op, err)
	return err
}

// Version is the client's release, as the program's build records the module mnemic.io/go, such as v1.2.0, or
// (devel) when the module is the program's own; empty when the build records none. The OpenTelemetry module names its
// instrumentation scope's version by it.
func Version() string {
	info, ok := debug.ReadBuildInfo()
	if !ok {
		return ""
	}
	if info.Main.Path == modulePath {
		return info.Main.Version
	}
	for _, dep := range info.Deps {
		if dep.Path == modulePath {
			if dep.Replace != nil && dep.Replace.Version != "" {
				return dep.Replace.Version
			}
			return dep.Version
		}
	}
	return ""
}

// modulePath is the client's module, as Go's module registry lists it.
const modulePath = "mnemic.io/go"
