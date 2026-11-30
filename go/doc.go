// SPDX-License-Identifier: Apache-2.0

// Package mnemic is the Go client for Mnemic: it connects to a Mnemic server over TCP or TLS and sends it MQL
// statements, their values always bound as parameters, and streams their answers with every value exact.
//
//	conn, err := mnemic.Connect(ctx, "tcps://app:secret@db.example.com/shop")
//	if err != nil {
//		return err
//	}
//	defer conn.Close()
//	rows, err := conn.Query(ctx, "FROM [Shop].[Orders] WHERE [Total] > @min", mnemic.Named("min", mnemic.MustParseDecimal("100.50")))
//	if err != nil {
//		return err
//	}
//	for row, err := range rows.All() {
//		if err != nil {
//			return err
//		}
//		fmt.Println(row.Get("Id"))
//	}
//
// Values decode into Go types that hold them exactly: INT8 to INT64 into int8 to int64, FLOAT32 and FLOAT64 into
// float32 and float64, DECIMAL into Decimal (scale and the sign of a zero kept), DATETIME into a time.Time in a fixed
// zone of its offset, DATEONLY into DateOnly, TIMEONLY into TimeOnly (ticks of 100 ns), GUID into UUID, BYTES into
// []byte, VECTOR into []float32, an OBJECT into an Object, an ARRAY into []any, a pinned reference into a
// PinnedReference, and NULL into nil. A parameter's MQL type follows its Go type, never its value (see
// protocol.AppendValue).
//
// Every blocking call takes a context: a statement whose context is done is cancelled under the committed-outcome
// rule, so a write that completed is reported with its result, never as cancelled. Errors are *Error for what the
// server reported (errors.Is(err, ClassConflict) tests a class), *ProtocolError for a server that broke the
// protocol, *ConnectionError for the transport, each failed request's with its RequestOutcome, *RefusedError for a
// request the client refused unsent on a connection that runs the next one, such as a statement too long for one
// frame, and *CanceledError for a statement its context cancelled.
//
// The protocol itself, without I/O, is package mnemic.io/go/protocol.
package mnemic
