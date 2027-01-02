// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"math/big"
	"time"

	"mnemic.io/go/protocol"
)

// The value types the protocol core decodes into, named here so a program imports one package.
type (
	// Decimal is an exact DECIMAL that keeps its scale and the sign of a zero.
	Decimal = protocol.Decimal
	// UUID is a GUID, the 16 bytes of an RFC 9562 UUID.
	UUID = protocol.UUID
	// DateOnly is a calendar date, DATEONLY.
	DateOnly = protocol.DateOnly
	// TimeOnly is a time of day in ticks of 100 ns, TIMEONLY.
	TimeOnly = protocol.TimeOnly
	// PinnedReference is a pinned reference's key and revision.
	PinnedReference = protocol.PinnedReference
	// Object is an OBJECT value: named values in schema order.
	Object = protocol.Object
	// Row is one row of a result.
	Row = protocol.Row
	// ResultSchema describes a result's columns.
	ResultSchema = protocol.ResultSchema
	// Field is one column of a result schema, or a nested field of one.
	Field = protocol.Field
	// Type is an MQL type.
	Type = protocol.Type
	// SessionState is what a session holds once a request settled.
	SessionState = protocol.SessionState
	// SubscriptionKind is what a subscription receives.
	SubscriptionKind = protocol.SubscriptionKind
	// SessionParameter is a session parameter a session starts with, which a Config's SessionParameters give.
	SessionParameter = protocol.SessionParameter
)

// The errors a connection reports.
type (
	// Error is a failure the server reported, with its class and its code: errors.As(err, &e) with var e *Error, or
	// errors.Is(err, ClassConflict) for a class.
	Error = protocol.ServerError
	// ErrorClass is an error's class, itself an error usable with errors.Is.
	ErrorClass = protocol.ErrorClass
	// ProtocolError is a server frame that broke the protocol, which faulted the connection.
	ProtocolError = protocol.ProtocolError
	// FaultCategory names the rule a faulting frame broke.
	FaultCategory = protocol.FaultCategory
	// ConnectionError is a failure of the transport, or a connection that ended or was closed.
	ConnectionError = protocol.ConnectionError
	// RequestOutcome says whether a request that failed without its answer was sent.
	RequestOutcome = protocol.RequestOutcome
	// BindingError is a value the client cannot bind as a parameter.
	BindingError = protocol.BindingError
	// RefusedError is a request the client refused before sending it on a connection that had not ended, such as a
	// statement too long for one frame; the connection runs the next statement as before.
	RefusedError = protocol.RefusedError
)

// The error classes (requests.md#error-classes).
const (
	ClassUser                 = protocol.ClassUser
	ClassTransient            = protocol.ClassTransient
	ClassConflict             = protocol.ClassConflict
	ClassCancellation         = protocol.ClassCancellation
	ClassValidation           = protocol.ClassValidation
	ClassResourcePressure     = protocol.ClassResourcePressure
	ClassStructuralCorruption = protocol.ClassStructuralCorruption
	ClassContractViolation    = protocol.ClassContractViolation
	ClassPluginFault          = protocol.ClassPluginFault
	ClassInternal             = protocol.ClassInternal
)

// The outcomes of a request that failed without its answer.
const (
	OutcomeNone    = protocol.OutcomeNone
	OutcomeNotSent = protocol.OutcomeNotSent
	OutcomeUnknown = protocol.OutcomeUnknown
)

// The session-state bits.
const (
	SessionTransaction       = protocol.SessionTransaction
	SessionJoinedTransaction = protocol.SessionJoinedTransaction
	SessionMigration         = protocol.SessionMigration
	SessionSettings          = protocol.SessionSettings
	SessionSubscriptions     = protocol.SessionSubscriptions
)

// The subscription kinds.
const (
	SubscriptionChange     = protocol.SubscriptionChange
	SubscriptionDependency = protocol.SubscriptionDependency
	SubscriptionPlugin     = protocol.SubscriptionPlugin
)

// ParseDecimal reads a decimal number exactly, keeping its scale; see protocol.ParseDecimal.
func ParseDecimal(s string) (Decimal, error) { return protocol.ParseDecimal(s) }

// MustParseDecimal is ParseDecimal that panics, for constants.
func MustParseDecimal(s string) Decimal { return protocol.MustParseDecimal(s) }

// ParseUUID reads a UUID's text.
func ParseUUID(s string) (UUID, error) { return protocol.ParseUUID(s) }

// MustParseUUID is ParseUUID that panics, for constants.
func MustParseUUID(s string) UUID { return protocol.MustParseUUID(s) }

// NewDecimal is unscaled × 10^-scale; see protocol.NewDecimal.
func NewDecimal(unscaled *big.Int, scale int) (Decimal, error) {
	return protocol.NewDecimal(unscaled, scale)
}

// DecimalFromInt64 is v at scale 0.
func DecimalFromInt64(v int64) Decimal { return protocol.DecimalFromInt64(v) }

// NewDateOnly is a calendar date, refusing one that does not exist.
func NewDateOnly(year int, month time.Month, day int) (DateOnly, error) {
	return protocol.NewDateOnly(year, month, day)
}

// DateOnlyOf is the calendar date of t's wall clock.
func DateOnlyOf(t time.Time) (DateOnly, error) { return protocol.DateOnlyOf(t) }

// ParseDateOnly reads yyyy-MM-dd.
func ParseDateOnly(s string) (DateOnly, error) { return protocol.ParseDateOnly(s) }

// NewTimeOnly is a time of day from its fields and the ticks of 100 ns below the second.
func NewTimeOnly(hour, minute, second int, ticks int64) (TimeOnly, error) {
	return protocol.NewTimeOnly(hour, minute, second, ticks)
}

// TimeOnlyOf is the time of day of t's wall clock, refusing a fraction finer than 100 ns.
func TimeOnlyOf(t time.Time) (TimeOnly, error) { return protocol.TimeOnlyOf(t) }

// ParseTimeOnly reads HH:mm:ss.fffffff.
func ParseTimeOnly(s string) (TimeOnly, error) { return protocol.ParseTimeOnly(s) }
