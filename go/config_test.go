// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"crypto/tls"
	"crypto/x509"
	"errors"
	"strings"
	"testing"
	"time"

	mnemic "mnemic.io/go"
)

// TestURLs reads the connection page's URLs and refuses, before any socket opens, everything its grammar refuses.
func TestURLs(t *testing.T) {
	accepted := []struct {
		url                            string
		host                           string
		port                           int
		tls                            bool
		database, user, password, addr string
	}{
		{"tcps://app:s3cret@db.example.com/shop", "db.example.com", 5150, true, "shop", "app", "s3cret", "db.example.com:5150"},
		{"tcp://app:p%40ss@[::1]:6000/", "::1", 6000, false, "", "app", "p@ss", "[::1]:6000"},
		{"tcps://app@db.example.com:5150/my%20db", "db.example.com", 5150, true, "my db", "app", "", "db.example.com:5150"},
		{"TCP://host", "host", 5150, false, "", "", "", "host:5150"},
		{"tcp://u:a:b@h/%e5%c3%a4", "", 0, false, "", "", "", ""},
		{"tcp://u:a:b@h/db", "h", 5150, false, "db", "u", "a:b", "h:5150"},
		{"tcp://%E5%95%8F:pw@127.0.0.1:1/x%2Fy", "127.0.0.1", 1, false, "x/y", "問", "pw", "127.0.0.1:1"},
		{"tcp://h:65535", "h", 65535, false, "", "", "", "h:65535"},
		{"tcp://[2001:db8::1]", "2001:db8::1", 5150, false, "", "", "", "[2001:db8::1]:5150"},
		{"tcp://[::ffff:1.2.3.4]:7/", "::ffff:1.2.3.4", 7, false, "", "", "", "[::ffff:1.2.3.4]:7"},
	}
	for _, c := range accepted {
		cfg, err := mnemic.ParseConfig(c.url)
		if c.host == "" {
			// %e5 alone is no UTF-8.
			if err == nil {
				t.Errorf("%s was accepted", c.url)
			}
			continue
		}
		if err != nil {
			t.Errorf("%s: %v", c.url, err)
			continue
		}
		if cfg.Host != c.host || cfg.Port != c.port || cfg.TLS != c.tls || cfg.Database != c.database || cfg.User != c.user || cfg.Password != c.password || cfg.Address() != c.addr ||
			cfg.CertificateFingerprint != "" {
			t.Errorf("%s read as %+v", c.url, cfg)
		}
	}
	// The connection page's URL with a fingerprint: ParseConfig gives the fingerprint's canonical text, in upper case
	// without its colons.
	cfg, err := mnemic.ParseConfig("tcps://app:s3cret@localhost/shop?fingerprint=" + strings.ToLower(spelled(fingerprint)))
	if err != nil || cfg.Host != "localhost" || cfg.Port != 5150 || !cfg.TLS || cfg.Database != "shop" || cfg.CertificateFingerprint != fingerprint {
		t.Errorf("the URL with a fingerprint read as %+v, %v", cfg, err)
	}
	for _, url := range []string{"http://h", "tcp:/h", "h:5150", "tcp://h?x=1", "tcp://h/db#f", "tcp://h/a/b", "tcp://h/a/", "tcp://a@b@h",
		"tcp://h/%", "tcp://h/%zz", "tcp://h/%2", "tcp://h/%ff", "tcp:///db", "tcp://u@/db", "tcp://[1.2.3.4]/", "tcp://[fe80::1%25eth0]/",
		"tcp://[::1/", "tcp://[::1]x", "tcp://h:/", "tcp://h:0", "tcp://h:65536", "tcp://h:123456", "tcp://h:+1", "tcp://h:1a", "tcp://ho%41st/",
		"tcp://h[x]/", "tcp://u:%G0@h/", "tcp://[]:1/"} {
		_, err := mnemic.ParseConfig(url)
		var urlErr *mnemic.URLError
		if !errors.As(err, &urlErr) {
			t.Errorf("%q: %v, want a *URLError", url, err)
		}
	}
}

// fingerprint is the conventions' example fingerprint, the kit's ecdsa-p256 certificate's.
const fingerprint = "5C8FF8EBC0FDA8176E71306CCD79810780031F5D787BCEA74C5B4549AB9BC3B6"

// TestFingerprints reads a fingerprint by the one grammar of every fingerprint a client is given
// (conventions.md#certificate-fingerprints): 64 hexadecimal digits in either case with an optional : between two pairs,
// and nothing else.
func TestFingerprints(t *testing.T) {
	want, err := mnemic.ParseFingerprint(fingerprint)
	if err != nil || want[0] != 0x5C || want[31] != 0xB6 {
		t.Fatalf("%x %v", want, err)
	}
	everyPair := spelled(fingerprint)
	for _, accepted := range []string{strings.ToLower(fingerprint), everyPair, strings.ToUpper(everyPair), fingerprint[:8] + ":" + fingerprint[8:16] + ":" + fingerprint[16:]} {
		if got, err := mnemic.ParseFingerprint(accepted); err != nil || got != want {
			t.Errorf("%q read as %X, %v", accepted, got, err)
		}
	}
	for _, refused := range []string{"", fingerprint[:62], fingerprint[:63], fingerprint + "0", fingerprint + "00", "G" + fingerprint[1:],
		fingerprint[:62] + "-1", strings.ReplaceAll(everyPair, ":", " "), ":" + fingerprint, fingerprint + ":", everyPair + ":",
		fingerprint[:2] + "::" + fingerprint[2:], fingerprint[:1] + ":" + fingerprint[1:], " " + fingerprint, fingerprint + " ",
		fingerprint[:62] + "００", fingerprint[:62] + "ÿÿ", ":"} {
		if got, err := mnemic.ParseFingerprint(refused); err == nil {
			t.Errorf("%q was accepted as %X", refused, got)
		}
	}
}

// TestConfigurationRefusals refuses, before a socket opens, what a connection could not do as asked: among it a
// fingerprint that names other bytes than the URL's, a fingerprint beside a certificate check of the application's
// own, since each would decide alone which certificate to trust, and a fingerprint beside authorities, which it would
// leave unused (conventions.md#certificate-fingerprints). Every case runs, so a case that fails is reported beside the
// rest.
func TestConfigurationRefusals(t *testing.T) {
	ownCheck := func(tls.ConnectionState) error { return nil }
	ownPeerCheck := func([][]byte, [][]*x509.Certificate) error { return nil }
	roots := x509.NewCertPool()
	refused := map[string]struct {
		url    string
		mutate func(*mnemic.Config)
	}{
		"a session parameter twice in another case": {"tcp://u:p@127.0.0.1:1/?set.kit.p=1", func(c *mnemic.Config) {
			c.SessionParameters = append(c.SessionParameters, mnemic.SessionParameter{Name: "Kit.P", Value: "1"})
		}},
		"a session parameter of an empty name": {"tcp://u:p@127.0.0.1:1/", func(c *mnemic.Config) { c.SessionParameters = []mnemic.SessionParameter{{Value: "1"}} }},
		"session parameters that do not fit a Connect": {"tcp://u:p@127.0.0.1:1/", func(c *mnemic.Config) {
			for _, name := range []string{"a", "b", "c", "d"} {
				c.SessionParameters = append(c.SessionParameters, mnemic.SessionParameter{Name: name, Value: strings.Repeat("v", 4096)})
			}
		}},
		"TLS options for tcp://":                          {"tcps://u:p@127.0.0.1:1/", func(c *mnemic.Config) { c.TLS = false; c.CertificateFingerprint = fingerprint }},
		"a URL's fingerprint for tcp://":                  {"tcps://u:p@127.0.0.1:1/?fingerprint=" + fingerprint, func(c *mnemic.Config) { c.TLS = false }},
		"a malformed fingerprint":                         {"tcps://u:p@127.0.0.1:1/", func(c *mnemic.Config) { c.CertificateFingerprint = "abc" }},
		"a fingerprint of pairs a space separates":        {"tcps://u:p@127.0.0.1:1/", func(c *mnemic.Config) { c.CertificateFingerprint = strings.ReplaceAll(spelled(fingerprint), ":", " ") }},
		"a fingerprint naming other bytes than the URL's": {"tcps://u:p@127.0.0.1:1/?fingerprint=" + fingerprint, func(c *mnemic.Config) { c.CertificateFingerprint = strings.Repeat("AB", 32) }},
		"a fingerprint beside VerifyConnection": {"tcps://u:p@127.0.0.1:1/", func(c *mnemic.Config) {
			c.CertificateFingerprint, c.TLSConfig = fingerprint, &tls.Config{VerifyConnection: ownCheck}
		}},
		"a fingerprint beside VerifyPeerCertificate": {"tcps://u:p@127.0.0.1:1/", func(c *mnemic.Config) {
			c.CertificateFingerprint, c.TLSConfig = fingerprint, &tls.Config{VerifyPeerCertificate: ownPeerCheck}
		}},
		"a fingerprint beside a check that skips verification": {"tcps://u:p@127.0.0.1:1/", func(c *mnemic.Config) {
			c.CertificateFingerprint, c.TLSConfig = fingerprint, &tls.Config{InsecureSkipVerify: true, VerifyConnection: ownCheck}
		}},
		"a URL's fingerprint beside VerifyConnection": {"tcps://u:p@127.0.0.1:1/?fingerprint=" + fingerprint, func(c *mnemic.Config) {
			c.TLSConfig = &tls.Config{VerifyConnection: ownCheck}
		}},
		"a URL's fingerprint, cleared from the Config, beside VerifyPeerCertificate": {"tcps://u:p@127.0.0.1:1/?fingerprint=" + fingerprint, func(c *mnemic.Config) {
			c.CertificateFingerprint, c.TLSConfig = "", &tls.Config{VerifyPeerCertificate: ownPeerCheck}
		}},
		"a fingerprint beside RootCAs": {"tcps://u:p@127.0.0.1:1/", func(c *mnemic.Config) {
			c.CertificateFingerprint, c.TLSConfig = fingerprint, &tls.Config{RootCAs: roots}
		}},
		"a URL's fingerprint beside RootCAs": {"tcps://u:p@127.0.0.1:1/?fingerprint=" + fingerprint, func(c *mnemic.Config) {
			c.TLSConfig = &tls.Config{RootCAs: roots}
		}},
		"TLS 1.1 allowed":                            {"tcps://u:p@127.0.0.1:1/", func(c *mnemic.Config) { c.TLSConfig = &tls.Config{MinVersion: tls.VersionTLS11} }},
		"no TLS 1.2 or 1.3":                          {"tcps://u:p@127.0.0.1:1/", func(c *mnemic.Config) { c.TLSConfig = &tls.Config{MaxVersion: tls.VersionTLS11} }},
		"verification skipped without a fingerprint": {"tcps://u:p@127.0.0.1:1/", func(c *mnemic.Config) { c.TLSConfig = &tls.Config{InsecureSkipVerify: true} }},
		"no host": {"tcps://u:p@127.0.0.1:1/", func(c *mnemic.Config) { c.Host = "" }},
		"port 0":  {"tcps://u:p@127.0.0.1:1/", func(c *mnemic.Config) { c.Port = 0 }},
	}
	for name, c := range refused {
		cfg, err := mnemic.ParseConfig(c.url)
		if err != nil {
			t.Errorf("%s: %v", name, err)
			continue
		}
		c.mutate(cfg)
		if _, err := mnemic.ConnectConfig(t.Context(), cfg); err == nil {
			t.Errorf("%s was accepted", name)
		} else if errors.As(err, new(*mnemic.ConnectionError)) {
			t.Errorf("%s reached the network: %v", name, err)
		}
		if _, err := mnemic.NewPoolConfig(&mnemic.PoolConfig{Config: *cfg}); err == nil {
			t.Errorf("a pool of %s was accepted", name)
		}
	}
	// What the conventions accept reaches the network, where nothing listens on port 1.
	accepted := map[string]struct {
		url    string
		mutate func(*mnemic.Config)
	}{
		"a fingerprint in the URL alone":                     {"tcps://u:p@127.0.0.1:1/?fingerprint=" + fingerprint, func(*mnemic.Config) {}},
		"a fingerprint in the Config alone":                  {"tcps://u:p@127.0.0.1:1/", func(c *mnemic.Config) { c.CertificateFingerprint = spelled(fingerprint) }},
		"the same fingerprint in both, spelled otherwise":    {"tcps://u:p@127.0.0.1:1/?fingerprint=" + fingerprint, func(c *mnemic.Config) { c.CertificateFingerprint = spelled(fingerprint) }},
		"a fingerprint beside a TLSConfig of other settings": {"tcps://u:p@127.0.0.1:1/?fingerprint=" + fingerprint, func(c *mnemic.Config) { c.TLSConfig = &tls.Config{ServerName: "db"} }},
		"verification skipped beside a check of the Config's": {"tcps://u:p@127.0.0.1:1/", func(c *mnemic.Config) {
			c.TLSConfig = &tls.Config{InsecureSkipVerify: true, VerifyConnection: ownCheck}
		}},
		"authorities without a fingerprint": {"tcps://u:p@127.0.0.1:1/", func(c *mnemic.Config) { c.TLSConfig = &tls.Config{RootCAs: roots} }},
	}
	for name, c := range accepted {
		cfg, err := mnemic.ParseConfig(c.url)
		if err != nil {
			t.Errorf("%s: %v", name, err)
			continue
		}
		c.mutate(cfg)
		cfg.ConnectTimeout = time.Second
		if _, err := mnemic.ConnectConfig(t.Context(), cfg); !errors.As(err, new(*mnemic.ConnectionError)) {
			t.Errorf("%s did not reach the network: %v", name, err)
		}
	}
}
