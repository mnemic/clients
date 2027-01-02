// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"errors"
	"fmt"
	"net"
	"net/netip"
	"slices"
	"strconv"
	"strings"
	"time"

	"mnemic.io/go/protocol"
)

// Reads says which server of a server group a declared read goes to (server-groups.md#choose-where-reads-go): a query
// that a pool may send elsewhere than to the server that takes writes. The server refuses one that writes.
type Reads string

// Where declared reads go. ReadsDefault stands for ReadsWritable in a Config and for the Config's in a RequestOptions.
const (
	ReadsDefault Reads = ""
	// ReadsWritable declares nothing: a query goes to the server that takes writes, as a write does.
	ReadsWritable Reads = "writable"
	// ReadsPreferWritable reads from the server that takes writes, or from one that only reads while there is none.
	ReadsPreferWritable Reads = "prefer-writable"
	// ReadsReadOnly reads from a server that only reads.
	ReadsReadOnly Reads = "read-only"
	// ReadsPreferReadOnly reads from a server that only reads, or from the one that takes writes while there is none.
	ReadsPreferReadOnly Reads = "prefer-read-only"
	// ReadsNearest reads from any of them, the fastest to answer.
	ReadsNearest Reads = "nearest"
)

func (r Reads) check() error {
	switch r {
	case ReadsDefault, ReadsWritable, ReadsPreferWritable, ReadsReadOnly, ReadsPreferReadOnly, ReadsNearest:
		return nil
	}
	return fmt.Errorf("mnemic: %q says nowhere to read; use writable, prefer-writable, read-only, prefer-read-only or nearest", string(r))
}

// The bounds of a staleness.
const (
	minStaleness = time.Millisecond
	maxStaleness = time.Hour
)

func checkStaleness(staleness time.Duration) error {
	if staleness < minStaleness || staleness > maxStaleness {
		return fmt.Errorf("mnemic: the staleness %s lies outside 1ms to 1h", staleness)
	}
	return nil
}

// maxAddresses is the most addresses, and the most fingerprints, a configuration gives.
const maxAddresses = 64

// ServerAddress is where a server listens.
type ServerAddress struct {
	// Host is a host name, an IPv4 address or an IPv6 address without brackets.
	Host string
	// Port is 1 to 65535.
	Port int
}

// String is host:port, an IPv6 host in brackets.
func (a ServerAddress) String() string {
	return net.JoinHostPort(a.Host, strconv.Itoa(a.Port))
}

// same reports whether two addresses are one: one port, and one host (protocol.SameHost).
func (a ServerAddress) same(b ServerAddress) bool {
	return a.Port == b.Port && protocol.SameHost(a.Host, b.Host)
}

// urlSettings are the settings of several servers that a URL gave, which a Config's own must agree with, as its
// fingerprint must (conventions.md#certificate-fingerprints).
type urlSettings struct {
	addresses    []ServerAddress
	fingerprints []string
	reads        Reads
	staleness    time.Duration
	direct       bool
	group        UUID
}

// readAddresses reads a URL's addresses, separated by commas.
func readAddresses(text string) ([]ServerAddress, error) {
	var addresses []ServerAddress
	for _, part := range strings.Split(text, ",") {
		address, err := readAddress(part)
		if err != nil {
			return nil, err
		}
		if slices.ContainsFunc(addresses, address.same) {
			return nil, refuse("address", "it names one address twice")
		}
		addresses = append(addresses, address)
	}
	if len(addresses) > maxAddresses {
		return nil, refuse("address", "it names %d addresses, more than %d", len(addresses), maxAddresses)
	}
	return addresses, nil
}

func readAddress(text string) (ServerAddress, error) {
	var host, portText string
	hasPort := false
	if strings.HasPrefix(text, "[") {
		end := strings.IndexByte(text, ']')
		if end < 0 {
			return ServerAddress{}, refuse("ipv6", "a bracketed host has no closing ]")
		}
		host = text[1:end]
		addr, err := netip.ParseAddr(host)
		if err != nil || !addr.Is6() || addr.Zone() != "" || strings.Contains(host, "%") {
			return ServerAddress{}, refuse("ipv6", "a bracketed host is no IPv6 address without a zone")
		}
		if after := text[end+1:]; after != "" {
			if after[0] != ':' {
				return ServerAddress{}, refuse("host", "a bracketed host is followed by something other than a port")
			}
			portText, hasPort = after[1:], true
		}
	} else {
		host, portText, hasPort = strings.Cut(text, ":")
		if strings.ContainsAny(host, "[]%@/") {
			return ServerAddress{}, refuse("host", "a host holds a character a host does not; an IPv6 address goes in brackets")
		}
	}
	if host == "" {
		return ServerAddress{}, refuse("host", "it names no host, or an empty one among several")
	}
	port := DefaultPort
	if hasPort {
		n, err := strconv.Atoi(portText)
		if len(portText) < 1 || len(portText) > 5 || strings.TrimLeft(portText, "0123456789") != "" || err != nil || n < 1 || n > 65535 {
			return ServerAddress{}, refuse("port", "a port is not 1 to 5 ASCII digits naming 1 to 65535")
		}
		port = n
	}
	return ServerAddress{Host: host, Port: port}, nil
}

// readStaleness reads 1 to 9 ASCII digits and ms, s, m or h, from 1ms to 1h.
func readStaleness(text string) (time.Duration, bool) {
	digits := len(text) - len(strings.TrimLeft(text, "0123456789"))
	units := map[string]time.Duration{"ms": time.Millisecond, "s": time.Second, "m": time.Minute, "h": time.Hour}
	unit, known := units[text[digits:]]
	if digits < 1 || digits > 9 || !known {
		return 0, false
	}
	n, _ := strconv.ParseInt(text[:digits], 10, 64)
	if n > int64(maxStaleness/unit) {
		return 0, false
	}
	staleness := time.Duration(n) * unit
	return staleness, checkStaleness(staleness) == nil
}

// readGroup reads a group's identity, 32 hexadecimal digits written 8-4-4-4-12 and not all zero.
func readGroup(text string) (UUID, bool) {
	var group UUID
	if len(text) != 36 {
		return group, false
	}
	at := 0
	for i := 0; i < len(text); i++ {
		if i == 8 || i == 13 || i == 18 || i == 23 {
			if text[i] != '-' {
				return group, false
			}
			continue
		}
		if !isHex(text[i]) {
			return group, false
		}
		group[at/2] = group[at/2]<<4 | unhex(text[i])
		at++
	}
	return group, group != UUID{}
}

// readFingerprints reads a URL's fingerprint parameter: one fingerprint, or up to 64 different ones, separated by
// commas once decoded, beside several addresses.
func readFingerprints(value string, addresses int) ([]string, error) {
	decoded, err := percentDecode(value, "fingerprint")
	if err != nil {
		return nil, err
	}
	var fingerprints []string
	for _, part := range strings.Split(decoded, ",") {
		fingerprint, err := ParseFingerprint(part)
		if err != nil {
			return nil, refuse("fingerprint", "its fingerprint is not 64 hexadecimal digits with an optional : between two pairs")
		}
		text := fingerprintText(fingerprint)
		if slices.Contains(fingerprints, text) {
			return nil, refuse("fingerprint", "it names one fingerprint twice")
		}
		fingerprints = append(fingerprints, text)
	}
	switch {
	case len(fingerprints) > 1 && addresses < 2:
		return nil, refuse("fingerprint", "it names several fingerprints beside one address, whose server has one certificate")
	case len(fingerprints) > maxAddresses:
		return nil, refuse("fingerprint", "it names %d fingerprints, more than %d", len(fingerprints), maxAddresses)
	}
	return fingerprints, nil
}

// addresses are where the configuration connects: Addresses, or the URL's when they were cleared, or Host and Port.
func (c *Config) addresses() []ServerAddress {
	switch {
	case len(c.Addresses) > 0:
		return c.Addresses
	case len(c.url.addresses) > 1 && c.Host != "" && c.url.addresses[0].same(ServerAddress{c.Host, c.Port}):
		return c.url.addresses
	}
	return []ServerAddress{{c.Host, c.Port}}
}

// at is the configuration for one of the servers: its address alone, and the fingerprints it is trusted by.
func (c *Config) at(address ServerAddress, fingerprints []string) *Config {
	copied := *c
	copied.Host, copied.Port, copied.Addresses, copied.url = address.Host, address.Port, nil, urlSettings{}
	copied.CertificateFingerprint, copied.CertificateFingerprints = "", fingerprints
	return &copied
}

func (c *Config) reads() Reads {
	switch {
	case c.Reads != ReadsDefault:
		return c.Reads
	case c.url.reads != ReadsDefault:
		return c.url.reads
	}
	return ReadsWritable
}

func (c *Config) staleness() time.Duration {
	if c.Staleness != 0 {
		return c.Staleness
	}
	return c.url.staleness
}

func (c *Config) direct() bool {
	return c.Direct || c.url.direct
}

func (c *Config) group() UUID {
	if c.Group != (UUID{}) {
		return c.Group
	}
	return c.url.group
}

// fingerprints are the fingerprints the configuration trusts a server by, one of which its certificate must have: the
// Config's own, or the URL's when those were cleared, or none. Each must be one ParseFingerprint reads.
func (c *Config) fingerprints() []string {
	own := make([]string, 0, 1+len(c.CertificateFingerprints))
	if c.CertificateFingerprint != "" {
		own = append(own, c.CertificateFingerprint)
	}
	if own = append(own, c.CertificateFingerprints...); len(own) > 0 {
		return own
	}
	return c.url.fingerprints
}

// errDiffers refuses a setting the URL gives too, with another value.
func errDiffers(setting, parameter string) error {
	return fmt.Errorf("mnemic: the Config's %s is another than the URL's %s; give the same in both, or one of them", setting, parameter)
}

// checkServers refuses what the configuration says of several servers and could not be followed.
func (c *Config) checkServers() error {
	if len(c.Addresses) > 0 {
		if len(c.Addresses) > maxAddresses {
			return fmt.Errorf("mnemic: the configuration names %d addresses, more than %d", len(c.Addresses), maxAddresses)
		}
		for i, address := range c.Addresses {
			if address.Host == "" || strings.ContainsAny(address.Host, "[]%@/,") {
				return errors.New("mnemic: an address of the configuration has no host, or one that holds a character a host does not; an IPv6 address goes without brackets")
			}
			if address.Port < 1 || address.Port > 65535 {
				return fmt.Errorf("mnemic: the port %d lies outside 1 to 65535", address.Port)
			}
			if slices.ContainsFunc(c.Addresses[:i], address.same) {
				return fmt.Errorf("mnemic: the configuration names the address %s twice", address)
			}
		}
		if c.Host != "" && !c.Addresses[0].same(ServerAddress{c.Host, c.Port}) {
			return errors.New("mnemic: the configuration's Host and Port are not the first of its Addresses; leave Host empty, or give the same address in both")
		}
		if len(c.url.addresses) > 1 && !slices.EqualFunc(c.Addresses, c.url.addresses, ServerAddress.same) {
			return errDiffers("Addresses", "addresses")
		}
	}
	if err := c.Reads.check(); err != nil {
		return err
	}
	if c.url.reads != ReadsDefault && c.Reads != ReadsDefault && c.Reads != c.url.reads {
		return errDiffers("Reads", "reads")
	}
	if c.Staleness != 0 {
		if err := checkStaleness(c.Staleness); err != nil {
			return err
		}
		if c.url.staleness != 0 && c.Staleness != c.url.staleness {
			return errDiffers("Staleness", "staleness")
		}
	}
	if c.url.group != (UUID{}) && c.Group != (UUID{}) && c.Group != c.url.group {
		return errDiffers("Group", "group")
	}
	if c.direct() && len(c.addresses()) > 1 {
		return errors.New("mnemic: a client that stays on one address (Direct) was given several; give the one")
	}
	return nil
}
