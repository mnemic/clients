// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"errors"
	"net/netip"
	"slices"
	"testing"

	mnemic "mnemic.io/go"
	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

// TestKitURLs reads every accepted URL of urls.json to its parts, its certificate fingerprint in its canonical text and
// its session parameters in the order the client writes them among them, its connection server-level exactly when the kit says so, and refuses every refused one before any
// connection, naming the rule it breaks.
func TestKitURLs(t *testing.T) {
	var urls struct {
		Accepted []struct {
			Name        string  `json:"name"`
			URL         string  `json:"url"`
			Scheme      string  `json:"scheme"`
			User        *string `json:"user"`
			Password    *string `json:"password"`
			Host        string  `json:"host"`
			Port        int     `json:"port"`
			Database    string  `json:"database"`
			ServerLevel bool    `json:"serverLevel"`
			Fingerprint *string `json:"fingerprint"`
			// SessionParameters are in the order a client writes them, each required; absent for a URL without any.
			SessionParameters []struct {
				Name  string `json:"name"`
				Value string `json:"value"`
			} `json:"sessionParameters"`
		} `json:"accepted"`
		Refused []struct {
			Name string `json:"name"`
			URL  string `json:"url"`
			Rule string `json:"rule"`
		} `json:"refused"`
	}
	kit.Read(t, "urls.json", &urls)
	if len(urls.Accepted) == 0 || len(urls.Refused) == 0 {
		t.Fatal("urls.json holds no accepted or no refused URL")
	}
	text := func(s *string) string {
		if s == nil {
			return ""
		}
		return *s
	}
	for _, v := range urls.Accepted {
		t.Run("accepted/"+v.Name, func(t *testing.T) {
			cfg, err := mnemic.ParseConfig(v.URL)
			if err != nil {
				t.Fatal(err)
			}
			scheme := "tcp"
			if cfg.TLS {
				scheme = "tcps"
			}
			sameHost := cfg.Host == v.Host
			if want, err := netip.ParseAddr(v.Host); err == nil && !sameHost {
				got, err := netip.ParseAddr(cfg.Host)
				sameHost = err == nil && got == want
			}
			// A Config holds no password as the empty one: a Connect carries the same bytes for both.
			if scheme != v.Scheme || cfg.User != text(v.User) || cfg.Password != text(v.Password) || !sameHost || cfg.Port != v.Port ||
				cfg.Database != v.Database || protocol.IsBlank(cfg.Database) != v.ServerLevel || cfg.CertificateFingerprint != text(v.Fingerprint) {
				t.Fatalf("read as %s %q %q %q %d %q %q", scheme, cfg.User, cfg.Password, cfg.Host, cfg.Port, cfg.Database, cfg.CertificateFingerprint)
			}
			var parameters []mnemic.SessionParameter
			for _, p := range v.SessionParameters {
				parameters = append(parameters, mnemic.SessionParameter{Name: p.Name, Value: p.Value})
			}
			if !slices.Equal(cfg.SessionParameters, parameters) {
				t.Fatalf("its session parameters read as %v, want %v", cfg.SessionParameters, parameters)
			}
			// The connection the URL opens is server-level exactly when the kit says so: the Connect carries the
			// database as decoded, and the core binds the session to it unless it is blank by the White_Space set.
			core := protocol.NewConn(protocol.Options{})
			id, err := core.Connect(cfg.Database, cfg.User, cfg.Password)
			if err != nil {
				t.Fatal(err)
			}
			core.Receive(kit.ConnectOk(id, 1, "1.0.0"))
			if core.Phase() != protocol.PhaseReady || core.Bound() == v.ServerLevel {
				t.Fatalf("the Connect for %q: phase %s, bound %t", cfg.Database, core.Phase(), core.Bound())
			}
		})
	}
	for _, v := range urls.Refused {
		t.Run("refused/"+v.Name, func(t *testing.T) {
			_, err := mnemic.ParseConfig(v.URL)
			var refused *mnemic.URLError
			if !errors.As(err, &refused) {
				t.Fatalf("not refused: %v", err)
			}
			if refused.Rule != v.Rule {
				t.Fatalf("refused by the rule %q, not %q: %v", refused.Rule, v.Rule, err)
			}
		})
	}
}
