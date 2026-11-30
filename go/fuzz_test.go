// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"crypto/sha256"
	"crypto/x509"
	"encoding/hex"
	"encoding/pem"
	"errors"
	"strings"
	"testing"
	"unicode/utf8"

	mnemic "mnemic.io/go"
	"mnemic.io/go/internal/kit"
	"mnemic.io/go/internal/mql"
	"mnemic.io/go/protocol"
)

// FuzzParseConfig holds that the URL reader never panics, refuses only with a *URLError, and that what it accepts is
// a host without a character the grammar keeps out of one, a port in range, and a fingerprint only on a tcps:// URL,
// in its canonical text.
func FuzzParseConfig(f *testing.F) {
	for _, url := range []string{"tcps://app:s3cret@db.example.com/shop", "tcp://app:p%40ss@[::1]:6000/", "tcps://app@db.example.com:5150/my%20db", "tcp://h:0", "tcp://[fe80::1%25x]/",
		"tcps://h/db?fingerprint=5C:8F:F8:EB:C0:FD:A8:17:6E:71:30:6C:CD:79:81:07:80:03:1F:5D:78:7B:CE:A7:4C:5B:45:49:AB:9B:C3:B6",
		"tcps://h?fingerprint=%35%438FF8EBC0FDA8176E71306CCD79810780031F5D787BCEA74C5B4549AB9BC3B6", "tcp://h/db?fingerprint=", "tcps://h/db?fingerprint&fingerprint"} {
		f.Add(url)
	}
	f.Fuzz(func(t *testing.T, url string) {
		cfg, err := mnemic.ParseConfig(url)
		if err != nil {
			var urlErr *mnemic.URLError
			if !errors.As(err, &urlErr) {
				t.Fatalf("refused with %T: %v", err, err)
			}
			return
		}
		if cfg.Host == "" || cfg.Port < 1 || cfg.Port > 65535 || strings.ContainsAny(cfg.Host, "/@%[]") || !utf8.ValidString(cfg.User+cfg.Password+cfg.Database) {
			t.Fatalf("%q read as %+v", url, cfg)
		}
		if cfg.CertificateFingerprint != "" {
			digits, err := mnemic.ParseFingerprint(cfg.CertificateFingerprint)
			if !cfg.TLS || err != nil || cfg.CertificateFingerprint != strings.ToUpper(hex.EncodeToString(digits[:])) {
				t.Fatalf("%q read the fingerprint %q", url, cfg.CertificateFingerprint)
			}
		}
	})
}

// FuzzCertificateFingerprint holds that the walk to a certificate's subjectPublicKeyInfo never panics, and that for
// every certificate x509 parses it finds the bytes x509 finds, which x509 cuts out of the certificate as it writes them.
// The corpus is the kit's certificates.
func FuzzCertificateFingerprint(f *testing.F) {
	var certificates struct {
		Certificates []struct {
			PEM string `json:"pem"`
		} `json:"certificates"`
	}
	kit.Read(f, "fingerprints.json", &certificates)
	for _, c := range certificates.Certificates {
		block, _ := pem.Decode([]byte(c.PEM))
		f.Add(block.Bytes)
	}
	f.Fuzz(func(t *testing.T, der []byte) {
		got, ok := mnemic.CertificateFingerprintOf(der)
		parsed, err := x509.ParseCertificate(der)
		if err != nil {
			return
		}
		if want := sha256.Sum256(parsed.RawSubjectPublicKeyInfo); !ok || got != want {
			t.Fatalf("% X: the walk found %X (%t), x509 %X", der, got, ok, want)
		}
	})
}

// FuzzQuoteName holds that QuoteName refuses only a name MQL reads as none, empty, white space alone, holding NUL or not
// UTF-8, and that every name it writes reads back as itself: the bracketed text, followed by a statement, places a
// value only after the name's closing bracket.
func FuzzQuoteName(f *testing.F) {
	for _, name := range []string{"Orders", "x[y]z", "a'b]c'", "it''s", "O'Brien", "a]]b", "[]", "]", " ", "x].[y"} {
		f.Add(name)
	}
	f.Fuzz(func(t *testing.T, name string) {
		quoted, err := mnemic.QuoteName(name)
		if err != nil {
			if !protocol.IsBlank(name) && utf8.ValidString(name) && !strings.ContainsRune(name, 0) {
				t.Fatalf("%q was refused: %v", name, err)
			}
			return
		}
		if quoted != "["+strings.ReplaceAll(name, "]", "]]")+"]" {
			t.Fatalf("%q was written as %q", name, quoted)
		}
		if read, rule := mql.Unquote(quoted); rule != "" || read != name {
			t.Fatalf("%q was written as %q, which reads as %q (%s)", name, quoted, read, rule)
		}
		text, args, err := new(mnemic.Builder).Text("FROM ").Name(name).Text(" LIMIT ").Value(1).Build()
		if err != nil || len(args) != 1 || !strings.HasSuffix(text, " LIMIT @p1") {
			t.Fatalf("the name %q leaves the statement %q (%v)", name, text, err)
		}
	})
}

// FuzzBuilder holds that a value Build places between two texts is a parameter of its own where the lexer reads it,
// named apart from every parameter the texts use, or that Build refuses it.
func FuzzBuilder(f *testing.F) {
	for _, c := range [][2]string{{"FROM [A].[B] WHERE [N] = ", ""}, {"SET ([Tags]: [", "])"}, {"WHERE [N] = '", "'"},
		{"FROM [O'Brien] WHERE [x]]y] = ", " AND [Z] = @p1"}, {"([Copy]: [ ", "])"}, {"-- ", "\n"}, {"[a]: [/* x */", "]"}} {
		f.Add(c[0], c[1])
	}
	f.Fuzz(func(t *testing.T, before, after string) {
		text, args, err := new(mnemic.Builder).Text(before).Value(1).Text(after).Build()
		if err != nil {
			return
		}
		name := args[0].(mnemic.NamedArg).Name
		if text != before+"@"+name+after {
			t.Fatalf("%q and %q built as %q", before, after, text)
		}
		scanner := mql.NewScanner(text)
		placed := false
		for {
			token, ok := scanner.Next()
			if !ok {
				break
			}
			if token.Kind == mql.Parameter && text[token.Start+1:token.End] == name {
				if placed || token.Start != len(before) {
					t.Fatalf("%q holds the parameter %s elsewhere", text, name)
				}
				placed = true
			}
		}
		if !placed {
			t.Fatalf("%q does not read the value as the parameter %s", text, name)
		}
	})
}
