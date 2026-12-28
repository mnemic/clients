// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"crypto/subtle"
	"crypto/tls"
	"errors"
	"fmt"
	"strings"
	"time"
)

// FingerprintError is a server certificate its fingerprint refused, before the password is sent: the SHA-256 of its
// subjectPublicKeyInfo is not the fingerprint the client was given, or it lies outside its validity period.
type FingerprintError struct {
	// Reason says which check failed.
	Reason string
}

func (e *FingerprintError) Error() string {
	return "mnemic: the server's certificate is refused: " + e.Reason
}

// tlsConfig is the TLS setup of a tcps:// connection: TLS 1.2 or 1.3, the system roots unless the caller's base
// names others, the URL's host as the server name, and with a fingerprint the fingerprint's two checks in place of the
// chain and host-name checks.
func (c *Config) tlsConfig() (*tls.Config, error) {
	var cfg *tls.Config
	if c.TLSConfig != nil {
		cfg = c.TLSConfig.Clone()
	} else {
		cfg = &tls.Config{}
	}
	if cfg.MinVersion == 0 {
		cfg.MinVersion = tls.VersionTLS12
	}
	if cfg.ServerName == "" {
		cfg.ServerName = c.Host
	}
	texts := c.fingerprints()
	if len(texts) == 0 {
		return cfg, nil
	}
	fingerprints := make([][32]byte, len(texts))
	for i, text := range texts {
		var err error
		if fingerprints[i], err = ParseFingerprint(text); err != nil {
			return nil, err
		}
	}
	// The fingerprint takes the place of the chain and the host name, so the standard verification is skipped and the
	// fingerprint's checks run on the leaf the server presented, on a resumed session too. check refused a base whose
	// own VerifyConnection, VerifyPeerCertificate or RootCAs would stand beside it, so none is replaced or left unused
	// here. The validity period is read by the base's clock, as the standard verification reads it.
	now := time.Now
	if cfg.Time != nil {
		now = cfg.Time
	}
	cfg.InsecureSkipVerify = true
	cfg.VerifyConnection = func(state tls.ConnectionState) error {
		return checkFingerprint(fingerprints, state, now())
	}
	return cfg, nil
}

// checkFingerprint accepts the certificate the server presented when the fingerprint of its own DER bytes is one of those
// given, compared in constant time, and now lies within its validity period. crypto/tls has parsed that certificate
// with x509 before VerifyConnection runs, so the walk reads a certificate x509 read.
func checkFingerprint(given [][32]byte, state tls.ConnectionState, now time.Time) error {
	if len(state.PeerCertificates) == 0 {
		return &FingerprintError{Reason: "the server presented no certificate"}
	}
	leaf := state.PeerCertificates[0]
	presented, ok := certificateFingerprint(leaf.Raw)
	if !ok {
		return &FingerprintError{Reason: "its DER holds no subjectPublicKeyInfo to take a fingerprint of"}
	}
	matches, texts := 0, make([]string, len(given))
	for i, fingerprint := range given {
		matches |= subtle.ConstantTimeCompare(presented[:], fingerprint[:])
		texts[i] = fingerprintText(fingerprint)
	}
	if matches != 1 {
		return &FingerprintError{Reason: fmt.Sprintf("its fingerprint is %s, not the %s given", fingerprintText(presented), strings.Join(texts, " or "))}
	}
	if now.Before(leaf.NotBefore) || now.After(leaf.NotAfter) {
		return &FingerprintError{Reason: fmt.Sprintf("it is valid from %s to %s, not now", leaf.NotBefore.Format(time.RFC3339), leaf.NotAfter.Format(time.RFC3339))}
	}
	return nil
}

// untrusted reports whether a connection failed because the server's certificate is not trusted.
func untrusted(err error) bool {
	return errors.As(err, new(*FingerprintError)) || errors.As(err, new(*tls.CertificateVerificationError))
}
