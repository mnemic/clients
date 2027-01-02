// SPDX-License-Identifier: Apache-2.0

package protocol

import (
	"cmp"
	"encoding/binary"
	"errors"
	"fmt"
	"slices"
	"strings"
	"unicode/utf8"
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
	// FeatureSessionEnded reads the SessionEnded frame, Transient/SESSION_ENDED with the plugin's reason, when a server
	// plugin ends the session, in place of SessionTerminated.
	FeatureSessionEnded
	// FeatureLostTransactionRefusal reads, for each statement of a transaction the session lost, the class and code the
	// loss names, such as those a fenced database's COMMIT fails with, in place of User/TX_ABORTED, so a transaction
	// function runs it again when that class is a retryable one.
	FeatureLostTransactionRefusal
	// FeatureStatementAnnotations reads a StatementAnnotations frame before the terminal frame of each statement's answer
	// whose values a server plugin set.
	FeatureStatementAnnotations
	// FeatureServerGroup reads the report of the server's group at the end of the Connect-Ok, and a ServerGroup frame when
	// it changes, where the server has one (server-groups.md).
	FeatureServerGroup
	// FeatureServedHere reads nothing else: the server serves the session itself, and asks no session router, as a client
	// asks that chose the server.
	FeatureServedHere
)

// FeaturesRead is every feature this client reads, which each of its connections asks for.
const FeaturesRead = FeatureStatementDrained | FeatureSessionEnded | FeatureLostTransactionRefusal | FeatureStatementAnnotations | FeatureServerGroup | FeatureServedHere

var featureNames = [...]string{"StatementDrained", "SessionEnded", "LostTransactionRefusal", "StatementAnnotations", "ServerGroup", "ServedHere"}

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

// The limits of the session parameters a Connect gives (connection.md#connectwithsessionparameters).
const (
	MaxSessionParameters         = 64
	MaxSessionParameterNameBytes = 127
	MaxSessionParameterValue     = 4096
)

// SessionParameter is a session parameter a session starts with: its name, as SET names it, and its value, the text
// between the quotes of a SET. The value is the session's baseline, which SET overrides and a ResetSession returns to.
// It is never a credential: SHOW reports it, and a refusal quotes it.
type SessionParameter struct {
	Name  string
	Value string
	// Optional starts the session without the parameter where the database does not have it or refuses its value, and
	// where the server predates session parameters at connect. A parameter that is not optional fails the connect there.
	Optional bool
}

// OrderSessionParameters are the parameters in the order a client writes them, the ascending order of their names, each
// folded as names are (FoldCase) and compared code point by code point; or why no server takes them: a name twice
// without regard to case, more than MaxSessionParameters of them, a name that is not 1 to MaxSessionParameterNameBytes
// ASCII letters, digits, _ and ., or a value that is not strict UTF-8 of at most MaxSessionParameterValue bytes. A
// refusal never quotes a value.
func OrderSessionParameters(parameters []SessionParameter) ([]SessionParameter, error) {
	if len(parameters) > MaxSessionParameters {
		return nil, fmt.Errorf("mnemic: %d session parameters were given, more than the %d a connect takes", len(parameters), MaxSessionParameters)
	}
	for _, p := range parameters {
		switch {
		case p.Name == "":
			return nil, errors.New("mnemic: a session parameter has an empty name")
		case len(p.Name) > MaxSessionParameterNameBytes:
			return nil, fmt.Errorf("mnemic: a session parameter's name is %d bytes, more than %d", len(p.Name), MaxSessionParameterNameBytes)
		case strings.IndexFunc(p.Name, func(r rune) bool { return !isSessionParameterNameChar(r) }) >= 0:
			return nil, fmt.Errorf("mnemic: the session parameter name %q holds a character other than an ASCII letter, a digit, . and _", p.Name)
		case len(p.Value) > MaxSessionParameterValue:
			return nil, fmt.Errorf("mnemic: the value of the session parameter %q is %d bytes, more than %d", p.Name, len(p.Value), MaxSessionParameterValue)
		case !utf8.ValidString(p.Value):
			return nil, fmt.Errorf("mnemic: the value of the session parameter %q is not strict UTF-8", p.Name)
		}
	}
	// A name is ASCII, so its folded bytes compare as its code points do.
	ordered := slices.SortedFunc(slices.Values(parameters), func(a, b SessionParameter) int {
		return cmp.Compare(FoldCase(a.Name), FoldCase(b.Name))
	})
	for i := 1; i < len(ordered); i++ {
		if SameName(ordered[i-1].Name, ordered[i].Name) {
			return nil, fmt.Errorf("mnemic: the session parameter %q is given twice; names that differ only in case are the same", ordered[i].Name)
		}
	}
	return ordered, nil
}

func isSessionParameterNameChar(r rune) bool {
	return ('a' <= r && r <= 'z') || ('A' <= r && r <= 'Z') || ('0' <= r && r <= '9') || r == '_' || r == '.'
}

// ConnectRequest is what a Connect carries: the database to bind, empty or white space alone for none, the credentials,
// the features asked for and the session parameters the session starts with.
type ConnectRequest struct {
	Database string
	User     string
	Password string `json:"-"`
	// Features are left out of the frame when none is asked for, whose Connect is the one every client of the 1.0
	// releases sends.
	Features Features
	// Parameters, when there are any, make the frame a ConnectWithSessionParameters, which a Connect is otherwise.
	Parameters []SessionParameter
}

// Format prints the request for every verb of fmt with *** in place of its password.
func (req ConnectRequest) Format(f fmt.State, verb rune) {
	type bare ConnectRequest
	if req.Password != "" {
		req.Password = "***"
	}
	_, _ = fmt.Fprintf(f, fmt.FormatString(f, verb), bare(req))
}

// String is the request as %+v prints it, without its password.
func (req ConnectRequest) String() string {
	return fmt.Sprintf("%+v", req)
}

// GoString is the request as %#v prints it, without its password.
func (req ConnectRequest) GoString() string {
	return fmt.Sprintf("%#v", req)
}

// connectBody is a Connect's body: protocol version 1, then the database name, the user name, the password and the
// features asked for, if any; and with parameters, a ConnectWithSessionParameters's, whose features are always present
// and whose parameters follow them in order.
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
	if req.Features != 0 || len(req.Parameters) > 0 {
		b = binary.LittleEndian.AppendUint32(b, uint32(req.Features))
	}
	if len(req.Parameters) == 0 {
		return b, nil
	}
	ordered, err := OrderSessionParameters(req.Parameters)
	if err != nil {
		return nil, err
	}
	b = binary.LittleEndian.AppendUint16(b, uint16(len(ordered)))
	for _, p := range ordered {
		var flags byte
		if p.Optional {
			flags = 0x01
		}
		b = binary.LittleEndian.AppendUint16(append(b, flags), uint16(len(p.Name)))
		b = binary.LittleEndian.AppendUint16(append(b, p.Name...), uint16(len(p.Value)))
		b = append(b, p.Value...)
	}
	return b, nil
}

// AppendConnect appends a whole Connect frame that asks for no feature.
func AppendConnect(dst []byte, id uint32, database, user, password string) ([]byte, error) {
	return AppendConnectRequest(dst, id, ConnectRequest{Database: database, User: user, Password: password})
}

// AppendConnectRequest appends the whole frame carrying req: a Connect, or a ConnectWithSessionParameters when it gives
// any parameter.
func AppendConnectRequest(dst []byte, id uint32, req ConnectRequest) ([]byte, error) {
	body, err := connectBody(id, req)
	if err != nil {
		return nil, err
	}
	op := OpConnect
	if len(req.Parameters) > 0 {
		op = OpConnectWithSessionParameters
	}
	return AppendFrame(dst, op, body), nil
}

// CheckConnect refuses a Connect as ConnectWith refuses it on a new connection, before anything is sent, so a client
// refuses it before it opens a socket: text that is not strict UTF-8, parameters no server takes
// (OrderSessionParameters), and a frame longer than MaxFrameLengthBeforeConnect, with a *RefusedError.
func CheckConnect(req ConnectRequest) error {
	frame, err := AppendConnectRequest(nil, 1, req)
	if err != nil {
		return err
	}
	return fitFrame(RequestConnect, frame, MaxFrameLengthBeforeConnect)
}

// without is the Connect a client sends in place of req once a server refused it with refusal, and whether it sends
// one. A server that predates ConnectWithSessionParameters refuses its opcode, and one of the 1.0 releases the features
// as a malformed request, and each keeps the connection open. So parameters that are all optional are left out, since
// the session may start without them, and then the features, and the session reads what that server answers. Any other
// refusal, and that of a required parameter, is the server's answer.
func (req ConnectRequest) without(refusal *ErrorFrame) (ConnectRequest, bool) {
	if refusal.Class != ClassUser {
		return req, false
	}
	if len(req.Parameters) > 0 {
		required := slices.ContainsFunc(req.Parameters, func(p SessionParameter) bool { return !p.Optional })
		if refusal.Code != "UNKNOWN_OPCODE" || required {
			return req, false
		}
		req.Parameters = nil
		return req, true
	}
	if req.Features != 0 && refusal.Code == "MALFORMED_REQUEST" {
		req.Features = 0
		return req, true
	}
	return req, false
}
