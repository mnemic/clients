// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"context"
	"crypto/tls"
	"errors"
	"fmt"
	"net"
	"net/netip"
	"slices"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"

	"mnemic.io/go/protocol"
)

// DefaultPort is the port a server listens on unless its operator chose another.
const DefaultPort = 5150

// Defaults of a Config, the conventions' (conventions.md#defaults) and the row buffer's.
const (
	DefaultConnectTimeout      = 5 * time.Second
	DefaultTLSHandshakeTimeout = 10 * time.Second
	// DefaultConnectAnswerTimeout is the server's own authentication deadline.
	DefaultConnectAnswerTimeout = 30 * time.Second
	DefaultHeartbeatInterval    = 20 * time.Second
	DefaultCancelGrace          = 5 * time.Second
	DefaultCancelledRowBytes    = 1 << 20
	DefaultRowBufferBytes       = 4 << 20
	DefaultSubscriptionBuffer   = 1024
)

// ErrTimeout is a bound of the client's that passed: opening the TCP connection, the TLS handshake, the Connect
// answer, or a cancelled or abandoned statement's grace. errors.Is finds it in the failure; a deadline of the caller's context is no bound of the client's.
var ErrTimeout = errors.New("mnemic: a bound of the client's passed")

// Config says how to reach one server as one user: what a connection URL names, and the options no URL carries.
// ParseConfig makes one from a URL; a Config is not modified by the connections opened with it.
type Config struct {
	// Host is a host name, an IPv4 address or an IPv6 address without brackets.
	Host string
	// Port is 1 to 65535.
	Port int
	// Database is the database the connection binds, sent as it is written, white space around a name included; empty
	// or white space alone, by Unicode's White_Space set (framing.md#white-space), a no-break space or an ideographic
	// space alone included, it opens a server-level connection (conventions.md#connection-urls).
	Database string
	// User and Password are the credentials the Connect carries.
	User     string
	Password string
	// secret gives the password of a configuration a connection or a pool holds, whose Password is then empty: printing
	// what holds the configuration, with any verb, prints an address in its place.
	secret func() string
	// TLS is set for tcps://, which connects over TLS, and clear for tcp://.
	TLS bool
	// SessionParameters are the session parameters the session starts with, on every connection of a pool: SET overrides
	// one, and SET … = DEFAULT, RESET and the reset of a pooled connection return to it
	// (conventions.md#session-parameters-at-connect). ParseConfig puts the URL's set. parameters here, each required, in
	// the order of their names, and the program changes them as it changes the URL's database. A parameter is never a
	// credential: SHOW reports its value, and so does the audit record of a SET.
	SessionParameters []SessionParameter

	// TLSConfig is the base of the TLS setup: client certificates for mutual TLS, certificate authorities to trust in
	// place of the system's, and other settings. It must keep TLS 1.2 as its minimum and must verify the server
	// unless a fingerprint is given. Beside a fingerprint it holds no VerifyConnection or VerifyPeerCertificate of its
	// own, since each would decide alone which certificate to trust, and no RootCAs, since the fingerprint trusts one
	// key in place of every authority. ServerName defaults to Host. Nil uses the system roots.
	TLSConfig *tls.Config
	// CertificateFingerprint is the fingerprint of the server's certificate, the SHA-256 of its subjectPublicKeyInfo
	// as the certificate encodes it, which the server's startup log prints and its renewals keep
	// (conventions.md#certificate-fingerprints): 64 hexadecimal digits in either case with an optional : between two
	// pairs, as ParseFingerprint reads it. It replaces the chain and host-name checks; the certificate must still be
	// inside its validity period, by TLSConfig's Time when it sets one, and Go checks no revocation. ParseConfig sets it
	// to the URL's fingerprint parameter in its canonical text, the digits in upper case; a value that names other bytes
	// than the URL's is refused before a socket opens, and the URL's applies when it is cleared, so only a URL without
	// a fingerprint connects without one.
	CertificateFingerprint string
	// urlFingerprint is the canonical text of the fingerprint the URL's fingerprint parameter named, or empty.
	urlFingerprint string

	// ConnectTimeout bounds opening the TCP connection, resolving the host's name and trying every address it resolves
	// to together; zero means DefaultConnectTimeout. The context passed to Connect bounds it too.
	ConnectTimeout time.Duration
	// TLSHandshakeTimeout bounds the TLS handshake of a tcps:// connection; zero means DefaultTLSHandshakeTimeout.
	TLSHandshakeTimeout time.Duration
	// ConnectAnswerTimeout bounds the wait for the server's answer to the Connect, after which the connection closes;
	// zero means DefaultConnectAnswerTimeout.
	ConnectAnswerTimeout time.Duration
	// HeartbeatInterval is how long a connection may send nothing before it sends a Ping, which keeps an idle
	// connection inside the server's keep-alive timeout; zero means DefaultHeartbeatInterval and a negative value
	// turns the heartbeat off.
	HeartbeatInterval time.Duration
	// CancelGrace is how long a cancelled statement's answer may take before the connection is closed, since then
	// nothing tells what the statement did; zero means DefaultCancelGrace.
	CancelGrace time.Duration
	// CancelledRowBytes bounds the rows a cancelled statement's answer holds until its terminal frame says what they
	// are: past it the connection closes and the statement's outcome is unknown, so memory stays bounded
	// (requests.md#cancellation); zero means DefaultCancelledRowBytes.
	CancelledRowBytes int
	// RowBufferBytes bounds the rows a result holds unread before the connection stops reading the socket, which
	// makes the server wait for a slow reader; zero means DefaultRowBufferBytes. One row always fits.
	RowBufferBytes int

	// SubscriptionBuffer bounds the notifications one subscription holds unread before the connection stops reading
	// the socket, which makes the server wait for a slow reader; zero means DefaultSubscriptionBuffer.
	SubscriptionBuffer int

	// DialContext opens the TCP connection to an address "host:port"; nil dials every address the host resolves to,
	// in the resolver's order, until one connects.
	DialContext func(ctx context.Context, network, address string) (net.Conn, error)

	// ReportUnknownCommitOutcomes reports a COMMIT, and a statement sent on its own, that was written and never answered
	// as a *TxOutcomeUnknownError naming the transaction that may have committed, in place of the connection's failure,
	// which is its cause (conventions.md#unknown-commit-outcomes). Every request then asks for its commit's outcome, and a
	// statement sent on its own names the transaction it commits in, which servers of the 1.0 releases refuse with
	// MALFORMED_REQUEST. A read sent on its own is reported so too, since the client never reads a statement's text.
	ReportUnknownCommitOutcomes bool

	// StatementAnswered receives the answer to each statement the connection sent, once its answer arrived, with the
	// values the server's plugins set on it (conventions.md#statement-answers): the statements a transaction, a batch and
	// a subscription send among them, and not one whose connection ended before its answer. It is called before the call
	// that sent the statement returns, or before its rows end, and the connection reads nothing until it returns, so it
	// returns quickly and runs no statement on the connection. A panic in it is recovered, and the answer goes on to its
	// caller; one that has not returned when the statement's context ends holds up neither the caller nor the connection
	// any longer.
	// Nil reports nothing.
	StatementAnswered func(StatementAnswer)

	// Telemetry receives each statement's and batch's measurement; nil records nothing. The module
	// mnemic.io/go/otel implements it over OpenTelemetry.
	Telemetry Telemetry
}

// StatementAnswer is the answer to a statement, as a Config's StatementAnswered receives it.
type StatementAnswer struct {
	// MQL is the statement's text.
	MQL string
	// Succeeded is set for rows and for an acknowledgement, and clear for an error.
	Succeeded bool
	// Annotations are the values the server's plugins set on the answer, by name, a plugin's namespace, a dot and a name:
	// each a string, an int64 or a bool. It is empty, never nil, when the answer carried none.
	Annotations map[string]any
}

// URLError is a connection URL the client refuses before it opens any connection.
type URLError struct {
	// Rule names the one rule of the grammar the URL breaks, as the conformance kit's urls.json names it: scheme,
	// query, fragment, path, at, user, percent, utf8, host, ipv6, port, fingerprint, duplicate, tls or set.
	Rule string
	// Reason says what the URL breaks.
	Reason string
}

func (e *URLError) Error() string {
	return "mnemic: the connection URL is refused: " + e.Reason
}

func refuse(rule, format string, args ...any) error {
	return &URLError{Rule: rule, Reason: fmt.Sprintf(format, args...)}
}

// ParseConfig reads a connection URL by the grammar every client shares (connection.md#urls):
//
//	tcps://user:password@host:port/database?fingerprint=<fingerprint>&set.<name>=<value>
//
// The scheme is tcps, for TLS, or tcp, in any case; the port is 5150 when the URL names none; the host may be an
// IPv6 address in brackets, in any text form of RFC 4291; the user name, which is never empty, the password and the
// database are percent-decoded to strict UTF-8; an empty path, a lone / or a database of white space alone opens a
// server-level connection. The query holds, on a tcps URL alone, one fingerprint parameter, whose percent-decoded value
// ParseFingerprint reads: the server certificate's fingerprint, which the Config's CertificateFingerprint then holds in
// its canonical text; and, on either scheme, parameters whose names begin with set., each a session parameter the
// session starts with, its name after set. and its value after the first =, both percent-decoded, which the Config's
// SessionParameters then hold; every name as written in lower case. A query that holds anything else, a fingerprint
// named twice, a malformed fingerprint, a fingerprint on a tcp URL, a set. parameter without =, one no server takes
// (protocol.OrderSessionParameters), a fragment, a second path segment, a second @, an empty user name, a malformed
// percent-encoding, text that is not strict UTF-8, an empty host, a bracketed host that is no IPv6 address or names a
// zone, an empty :port and a port outside 1 to 65535 are refused with a *URLError that names the rule.
func ParseConfig(url string) (*Config, error) {
	if !utf8.ValidString(url) {
		return nil, refuse("utf8", "it is not strict UTF-8")
	}
	schemeEnd := strings.Index(url, "://")
	scheme := ""
	if schemeEnd >= 0 {
		scheme = strings.ToLower(url[:schemeEnd])
	}
	if scheme != "tcp" && scheme != "tcps" {
		return nil, refuse("scheme", "it is no URL such as tcps://user:password@host:5150/database, whose scheme is tcps or tcp")
	}
	rest := url[schemeEnd+3:]
	if strings.Contains(rest, "#") {
		return nil, refuse("fragment", "it has a fragment, which names nothing; percent-encode a # in a name as %%23")
	}
	rest, query, hasQuery := strings.Cut(rest, "?")
	authority, path, _ := strings.Cut(rest, "/")
	if strings.Contains(path, "/") {
		return nil, refuse("path", "it has more than one path segment; percent-encode a / in a database name as %%2F")
	}
	if strings.Count(authority, "@") > 1 {
		return nil, refuse("at", "it has a second @; percent-encode an @ in the user information as %%40")
	}
	userinfo, hostPort, hasUserinfo := strings.Cut(authority, "@")
	if !hasUserinfo {
		hostPort, userinfo = authority, ""
	}
	var host, portText string
	hasPort := false
	if strings.HasPrefix(hostPort, "[") {
		end := strings.IndexByte(hostPort, ']')
		if end < 0 {
			return nil, refuse("ipv6", "its bracketed host has no closing ]")
		}
		host = hostPort[1:end]
		addr, err := netip.ParseAddr(host)
		if err != nil || !addr.Is6() || addr.Zone() != "" || strings.Contains(host, "%") {
			return nil, refuse("ipv6", "its bracketed host is no IPv6 address without a zone")
		}
		after := hostPort[end+1:]
		if after != "" {
			if after[0] != ':' {
				return nil, refuse("host", "its bracketed host is followed by something other than a port")
			}
			portText, hasPort = after[1:], true
		}
	} else {
		host, portText, hasPort = strings.Cut(hostPort, ":")
		if strings.ContainsAny(host, "[]%@/") {
			return nil, refuse("host", "its host holds a character a host does not; an IPv6 address goes in brackets")
		}
	}
	if host == "" {
		return nil, refuse("host", "it names no host")
	}
	port := DefaultPort
	if hasPort {
		n, err := strconv.Atoi(portText)
		if len(portText) < 1 || len(portText) > 5 || strings.TrimLeft(portText, "0123456789") != "" || err != nil || n < 1 || n > 65535 {
			return nil, refuse("port", "its port is not 1 to 5 ASCII digits naming 1 to 65535")
		}
		port = n
	}
	cfg := &Config{Host: host, Port: port, TLS: scheme == "tcps"}
	var err error
	if hasUserinfo {
		user, password, _ := strings.Cut(userinfo, ":")
		if cfg.User, err = percentDecode(user, "user name"); err != nil {
			return nil, err
		}
		if cfg.User == "" {
			return nil, refuse("user", "its user information names no user; leave the user information out to give the credentials another way")
		}
		if cfg.Password, err = percentDecode(password, "password"); err != nil {
			return nil, err
		}
	}
	if cfg.Database, err = percentDecode(path, "database"); err != nil {
		return nil, err
	}
	if hasQuery {
		if cfg.urlFingerprint, cfg.SessionParameters, err = readQuery(query, cfg.TLS); err != nil {
			return nil, err
		}
		cfg.CertificateFingerprint = cfg.urlFingerprint
	}
	return cfg, nil
}

// readQuery reads a URL's query, the text after its ?: the canonical text of the fingerprint it names, empty for none,
// which only a tcps URL has, and the session parameters its set. parameters give, in the order they are written.
func readQuery(query string, overTLS bool) (string, []SessionParameter, error) {
	var parameters []SessionParameter
	value, found := "", false
	for _, parameter := range strings.Split(query, "&") {
		name, v, hasValue := strings.Cut(parameter, "=")
		if set, ok := strings.CutPrefix(name, "set."); ok {
			if !hasValue {
				return "", nil, refuse("set", "a set. parameter of its query has no =; write set.<name>=<value>")
			}
			p := SessionParameter{}
			var err error
			if p.Name, err = percentDecode(set, "session parameter's name"); err != nil {
				return "", nil, err
			}
			if p.Value, err = percentDecode(v, "session parameter's value"); err != nil {
				return "", nil, err
			}
			parameters = append(parameters, p)
			continue
		}
		if name != "fingerprint" {
			return "", nil, refuse("query", "its query holds something other than a fingerprint parameter and set. parameters, all a URL takes; percent-encode a ? in a name as %%3F")
		}
		if found {
			return "", nil, refuse("duplicate", "its query names the fingerprint more than once")
		}
		value, found = v, true
	}
	ordered, err := protocol.OrderSessionParameters(parameters)
	if err != nil {
		return "", nil, refuse("set", "%s", strings.TrimPrefix(err.Error(), "mnemic: "))
	}
	if !found {
		return "", ordered, nil
	}
	if !overTLS {
		return "", nil, refuse("tls", "it names a certificate fingerprint on a tcp:// URL, which has no TLS to check it; use tcps://")
	}
	decoded, err := percentDecode(value, "fingerprint")
	if err != nil {
		return "", nil, err
	}
	fingerprint, err := ParseFingerprint(decoded)
	if err != nil {
		return "", nil, refuse("fingerprint", "its fingerprint is not 64 hexadecimal digits with an optional : between two pairs")
	}
	return fingerprintText(fingerprint), ordered, nil
}

// percentDecode reads % and two hexadecimal digits as one byte and every other character as its own UTF-8.
func percentDecode(text, what string) (string, error) {
	if !strings.Contains(text, "%") {
		if !utf8.ValidString(text) {
			return "", refuse("utf8", "its %s is not strict UTF-8", what)
		}
		return text, nil
	}
	out := make([]byte, 0, len(text))
	for i := 0; i < len(text); i++ {
		if text[i] != '%' {
			out = append(out, text[i])
			continue
		}
		if i+2 >= len(text) || !isHex(text[i+1]) || !isHex(text[i+2]) {
			return "", refuse("percent", "its %s holds a %% that two hexadecimal digits do not follow; write a %% as %%25", what)
		}
		out = append(out, unhex(text[i+1])<<4|unhex(text[i+2]))
		i += 2
	}
	if !utf8.Valid(out) {
		return "", refuse("utf8", "its %s does not decode to strict UTF-8", what)
	}
	return string(out), nil
}

func isHex(c byte) bool {
	return ('0' <= c && c <= '9') || ('a' <= c && c <= 'f') || ('A' <= c && c <= 'F')
}

func unhex(c byte) byte {
	switch {
	case c <= '9':
		return c - '0'
	case c <= 'F':
		return c - 'A' + 10
	}
	return c - 'a' + 10
}

// Address is host:port, the IPv6 host in brackets.
func (c *Config) Address() string {
	return net.JoinHostPort(c.Host, strconv.Itoa(c.Port))
}

// fingerprint is the fingerprint the connection trusts the server by: CertificateFingerprint, or the URL's when it was
// cleared, or none.
func (c *Config) fingerprint() string {
	if c.CertificateFingerprint != "" {
		return c.CertificateFingerprint
	}
	return c.urlFingerprint
}

// clone is a copy of the configuration that a change of the original leaves as it is.
func (c *Config) clone() *Config {
	copied := *c
	copied.SessionParameters = slices.Clone(c.SessionParameters)
	return &copied
}

// password is the password the Connect carries, wherever the configuration keeps it.
func (c *Config) password() string {
	if c.secret != nil {
		return c.secret()
	}
	return c.Password
}

// held is a clone for a connection or a pool to hold, whose password nothing that prints it shows.
func (c *Config) held() *Config {
	copied := c.clone()
	password := c.password()
	copied.Password = ""
	copied.secret = func() string { return password }
	return copied
}

// given is a clone for the application, whose Password holds the password again.
func (c *Config) given() *Config {
	copied := c.clone()
	copied.Password, copied.secret = c.password(), nil
	return copied
}

// connectRequest is the Connect of a connection the configuration opens, which gives its session parameters and asks for
// every feature the client reads.
func (c *Config) connectRequest() protocol.ConnectRequest {
	return protocol.ConnectRequest{
		Database: c.Database, User: c.User, Password: c.password(), Features: protocol.FeaturesRead, Parameters: c.SessionParameters,
	}
}

func (c *Config) connectTimeout() time.Duration {
	if c.ConnectTimeout > 0 {
		return c.ConnectTimeout
	}
	return DefaultConnectTimeout
}

func (c *Config) tlsHandshakeTimeout() time.Duration {
	if c.TLSHandshakeTimeout > 0 {
		return c.TLSHandshakeTimeout
	}
	return DefaultTLSHandshakeTimeout
}

func (c *Config) connectAnswerTimeout() time.Duration {
	if c.ConnectAnswerTimeout > 0 {
		return c.ConnectAnswerTimeout
	}
	return DefaultConnectAnswerTimeout
}

func (c *Config) cancelledRowBytes() int {
	if c.CancelledRowBytes > 0 {
		return c.CancelledRowBytes
	}
	return DefaultCancelledRowBytes
}

func (c *Config) heartbeat() time.Duration {
	if c.HeartbeatInterval == 0 {
		return DefaultHeartbeatInterval
	}
	return c.HeartbeatInterval
}

func (c *Config) cancelGrace() time.Duration {
	if c.CancelGrace > 0 {
		return c.CancelGrace
	}
	return DefaultCancelGrace
}

func (c *Config) subscriptionBuffer() int {
	if c.SubscriptionBuffer > 0 {
		return c.SubscriptionBuffer
	}
	return DefaultSubscriptionBuffer
}

func (c *Config) rowBufferBytes() int {
	if c.RowBufferBytes > 0 {
		return c.RowBufferBytes
	}
	return DefaultRowBufferBytes
}

// check refuses, before any socket opens, what the connection could not do as asked.
func (c *Config) check() error {
	if c.Host == "" {
		return errors.New("mnemic: the configuration names no host")
	}
	if c.Port < 1 || c.Port > 65535 {
		return fmt.Errorf("mnemic: the port %d lies outside 1 to 65535", c.Port)
	}
	if err := protocol.CheckConnect(c.connectRequest()); err != nil {
		return err
	}
	fingerprint := c.fingerprint()
	if !c.TLS && (c.TLSConfig != nil || fingerprint != "") {
		return errors.New("mnemic: TLS options were given for a tcp:// connection, which sends no TLS; use tcps://")
	}
	if c.CertificateFingerprint != "" {
		given, err := ParseFingerprint(c.CertificateFingerprint)
		if err != nil {
			return err
		}
		if c.urlFingerprint != "" && fingerprintText(given) != c.urlFingerprint {
			return errors.New("mnemic: the Config's CertificateFingerprint names other bytes than the URL's fingerprint; give the same fingerprint in both, or one of them")
		}
	}
	// A fingerprint replaces every check of the base configuration's own, so a setting it would leave unused is refused
	// rather than dropped (conventions.md#certificate-fingerprints).
	if fingerprint != "" && c.TLSConfig != nil {
		if c.TLSConfig.VerifyConnection != nil || c.TLSConfig.VerifyPeerCertificate != nil {
			return errors.New("mnemic: a certificate fingerprint stands beside the TLS configuration's own VerifyConnection or VerifyPeerCertificate; " +
				"each would decide alone which certificate to trust, so give one of them")
		}
		if c.TLSConfig.RootCAs != nil {
			return errors.New("mnemic: a certificate fingerprint stands beside the TLS configuration's RootCAs; " +
				"the fingerprint trusts one key in place of every authority, so give one of them")
		}
	}
	if c.TLSConfig != nil {
		if v := c.TLSConfig.MinVersion; v != 0 && v < tls.VersionTLS12 {
			return errors.New("mnemic: the TLS configuration allows a version below TLS 1.2, which the server refuses")
		}
		if v := c.TLSConfig.MaxVersion; v != 0 && v < tls.VersionTLS12 {
			return errors.New("mnemic: the TLS configuration allows no version from TLS 1.2 on")
		}
		if c.TLSConfig.InsecureSkipVerify && fingerprint == "" && c.TLSConfig.VerifyConnection == nil && c.TLSConfig.VerifyPeerCertificate == nil {
			return errors.New("mnemic: the TLS configuration skips verifying the server without verifying it another way; trust it by its certificate's fingerprint instead")
		}
	}
	return nil
}
