// SPDX-License-Identifier: Apache-2.0

package protocol

import (
	"encoding/binary"
	"fmt"
	"strings"
)

// Features is a set of the answers a client asks for in its Connect beyond those every client gets
// (connection.md#features). A server answers the session as each bit it knows asks, for the session's whole life, and
// ignores a bit it does not know.
type Features uint32

// The features.
const (
	// FeatureStatementDrained reads Transient/STATEMENT_DRAINED for a statement the database stopped as it drained its
	// statements, in place of Cancellation/CANCELLED.
	FeatureStatementDrained Features = 1 << iota
)

// FeaturesRead is every feature this client reads, which each of its connections asks for.
const FeaturesRead = FeatureStatementDrained

var featureNames = [...]string{"StatementDrained"}

// String names the features that are set, as the connection page does, such as "StatementDrained", or "None".
func (f Features) String() string {
	if f == 0 {
		return "None"
	}
	var parts []string
	for i, name := range featureNames {
		if f&(1<<i) != 0 {
			parts = append(parts, name)
		}
	}
	if rest := f &^ (1<<len(featureNames) - 1); rest != 0 {
		parts = append(parts, fmt.Sprintf("0x%08x", uint32(rest)))
	}
	return strings.Join(parts, "|")
}

// ConnectRequest is what a Connect carries: the database to bind, empty or white space alone for none, the credentials
// and the features asked for.
type ConnectRequest struct {
	Database string
	User     string
	Password string
	// Features are left out of the frame when none is asked for, whose Connect is the one every client of the 1.0
	// releases sends.
	Features Features
}

// connectBody is a Connect's body: protocol version 1, then the database name, the user name, the password and the
// features asked for, if any.
func connectBody(id uint32, req ConnectRequest) ([]byte, error) {
	b := appendRequestID(make([]byte, 0, 20+len(req.Database)+len(req.User)+len(req.Password)), id)
	b = binary.LittleEndian.AppendUint16(b, ProtocolVersion)
	var err error
	if b, err = appendText16(b, req.Database, "the database name"); err != nil {
		return nil, err
	}
	if b, err = appendText16(b, req.User, "the user name"); err != nil {
		return nil, err
	}
	if b, err = appendText16(b, req.Password, "the password"); err != nil {
		return nil, err
	}
	if req.Features != 0 {
		b = binary.LittleEndian.AppendUint32(b, uint32(req.Features))
	}
	return b, nil
}

// AppendConnect appends a whole Connect frame that asks for no feature.
func AppendConnect(dst []byte, id uint32, database, user, password string) ([]byte, error) {
	return AppendConnectRequest(dst, id, ConnectRequest{Database: database, User: user, Password: password})
}

// AppendConnectRequest appends a whole Connect frame carrying req.
func AppendConnectRequest(dst []byte, id uint32, req ConnectRequest) ([]byte, error) {
	body, err := connectBody(id, req)
	if err != nil {
		return nil, err
	}
	return AppendFrame(dst, OpConnect, body), nil
}

// without is the Connect a client sends in place of req once a server refused it with refusal, and whether it sends
// one: a server of the 1.0 releases refuses the features as a malformed request and keeps the connection open, so the
// Connect goes again without them, and its session reads what 1.0 answers.
func (req ConnectRequest) without(refusal *ErrorFrame) (ConnectRequest, bool) {
	if refusal.Class != ClassUser {
		return req, false
	}
	if req.Features != 0 && refusal.Code == "MALFORMED_REQUEST" {
		req.Features = 0
		return req, true
	}
	return req, false
}
