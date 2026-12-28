// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"strings"
	"testing"
	"time"

	mnemic "mnemic.io/go"
)

const (
	groupOne = "0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13"
	otherKey = "00112233445566778899AABBCCDDEEFF00112233445566778899AABBCCDDEEFF"
)

func several(hosts ...string) []mnemic.ServerAddress {
	var addresses []mnemic.ServerAddress
	for _, host := range hosts {
		addresses = append(addresses, mnemic.ServerAddress{Host: host, Port: 5150})
	}
	return addresses
}

// TestSettingsOfSeveralServersThatDisagreeAreRefused gives a setting of several servers in the URL and in the Config: one
// that differs is refused before a socket opens, as a fingerprint is that names other bytes than the URL's, and so is a
// value the setting does not take.
func TestSettingsOfSeveralServersThatDisagreeAreRefused(t *testing.T) {
	for name, c := range map[string]struct {
		url    string
		change func(*mnemic.Config)
		says   string
	}{
		"other addresses":              {"tcp://a,b/db", func(c *mnemic.Config) { c.Addresses = several("a", "c") }, "Addresses"},
		"fewer addresses":              {"tcp://a,b/db", func(c *mnemic.Config) { c.Addresses = several("a") }, "Addresses"},
		"another first host":           {"tcp://a,b/db", func(c *mnemic.Config) { c.Host = "c" }, "first of its Addresses"},
		"a host beside other ones":     {"tcp://a/db", func(c *mnemic.Config) { c.Addresses = several("b", "a") }, "first of its Addresses"},
		"an address twice":             {"tcp://a/db", func(c *mnemic.Config) { c.Addresses = several("a", "A") }, "twice"},
		"one IPv6 address twice":       {"tcp://[::1]/db", func(c *mnemic.Config) { c.Addresses = several("::1", "0:0::1") }, "twice"},
		"sixty-five addresses":         {"tcp://a/db", func(c *mnemic.Config) { c.Addresses = several(strings.Split(strings.Repeat("a,", 64)+"b", ",")...) }, "more than 64"},
		"an address without a host":    {"tcp://a/db", func(c *mnemic.Config) { c.Addresses = several("a", "") }, "no host"},
		"an address without a port":    {"tcp://a/db", func(c *mnemic.Config) { c.Addresses = append(several("a"), mnemic.ServerAddress{Host: "b"}) }, "port"},
		"other reads":                  {"tcp://a/db?reads=nearest", func(c *mnemic.Config) { c.Reads = mnemic.ReadsWritable }, "Reads"},
		"reads that are none":          {"tcp://a/db", func(c *mnemic.Config) { c.Reads = "any" }, "nowhere to read"},
		"another staleness":            {"tcp://a/db?staleness=5s", func(c *mnemic.Config) { c.Staleness = 6 * time.Second }, "Staleness"},
		"a staleness over an hour":     {"tcp://a/db", func(c *mnemic.Config) { c.Staleness = time.Hour + 1 }, "1ms to 1h"},
		"a negative staleness":         {"tcp://a/db", func(c *mnemic.Config) { c.Staleness = -time.Second }, "1ms to 1h"},
		"another group":                {"tcp://a/db?group=" + groupOne, func(c *mnemic.Config) { c.Group[0]++ }, "Group"},
		"direct beside two addresses":  {"tcp://a,b/db", func(c *mnemic.Config) { c.Direct = true }, "Direct"},
		"another of two fingerprints":  {"tcps://a,b/db?fingerprint=" + fingerprint + "," + otherKey, func(c *mnemic.Config) { c.CertificateFingerprints = []string{strings.Repeat("AB", 32)} }, "CertificateFingerprint"},
		"one of two fingerprints":      {"tcps://a,b/db?fingerprint=" + fingerprint + "," + otherKey, func(c *mnemic.Config) { c.CertificateFingerprints = nil }, "CertificateFingerprint"},
		"a malformed second one":       {"tcps://a,b/db", func(c *mnemic.Config) { c.CertificateFingerprints = []string{"AB"} }, "64 hexadecimal"},
		"several fingerprints for tcp": {"tcp://a,b/db", func(c *mnemic.Config) { c.CertificateFingerprints = []string{fingerprint} }, "tcp://"},
	} {
		t.Run(name, func(t *testing.T) {
			cfg, err := mnemic.ParsePoolConfig(c.url)
			if err != nil {
				t.Fatal(err)
			}
			c.change(&cfg.Config)
			pool, err := mnemic.NewPoolConfig(cfg)
			if err == nil {
				pool.Close()
				t.Fatal("accepted")
			}
			if !strings.Contains(err.Error(), c.says) {
				t.Fatalf("refused, but not for %q: %v", c.says, err)
			}
			if _, connectErr := mnemic.ConnectConfig(t.Context(), &cfg.Config); connectErr == nil || connectErr.Error() != err.Error() {
				t.Fatalf("ConnectConfig says %v, and the pool %v", connectErr, err)
			}
		})
	}
}
