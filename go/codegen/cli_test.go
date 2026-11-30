// SPDX-License-Identifier: Apache-2.0

package codegen_test

import (
	"bytes"
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/pem"
	"errors"
	"math/big"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"testing"
	"time"

	"mnemic.io/go/codegen"
)

func run(env map[string]string, args ...string) (code int, stdout, stderr string) {
	var out, errs bytes.Buffer
	lookup := func(name string) (string, bool) {
		value, set := env[name]
		return value, set
	}
	code = codegen.Main(context.Background(), args, lookup, &out, &errs)
	return code, out.String(), errs.String()
}

// unreachable and unreachableTLS are server addresses nothing listens on.
const (
	unreachable    = "tcp://sa:secret@127.0.0.1:1/shop"
	unreachableTLS = "tcps://sa:secret@127.0.0.1:1/shop"
)

// authority writes a PEM file of one self-signed certificate authority and returns its path.
func authority(t *testing.T) string {
	t.Helper()
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	template := &x509.Certificate{SerialNumber: big.NewInt(1), Subject: pkix.Name{CommonName: "an authority"}, IsCA: true,
		BasicConstraintsValid: true, KeyUsage: x509.KeyUsageCertSign, NotBefore: time.Now().Add(-time.Hour), NotAfter: time.Now().Add(time.Hour)}
	der, err := x509.CreateCertificate(rand.Reader, template, template, &key.PublicKey, key)
	if err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(t.TempDir(), "authority.pem")
	if err := os.WriteFile(path, pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der}), 0o644); err != nil {
		t.Fatal(err)
	}
	return path
}

// TestUsage exits with 2 for every usage error before it connects anywhere, and with 0 for --help.
func TestUsage(t *testing.T) {
	out := filepath.Join(t.TempDir(), "catalog.go")
	if err := os.WriteFile(out+".pem", []byte("no certificate"), 0o644); err != nil {
		t.Fatal(err)
	}
	ca := authority(t)
	fingerprint := strings.Repeat("ab", 32)
	fingerprinted, other := unreachableTLS+"?fingerprint="+fingerprint, strings.Repeat("cd", 32)
	// A variable set but empty is refused as empty, with how to mend it: a MNEMIC_TLS_FINGERPRINT is offered --fingerprint
	// only where a fingerprint can be used, on a tcps:// URL without a CA file.
	const (
		emptyURL         = "mnemic-codegen: MNEMIC_URL is set but empty, which is no URL: set it to a URL, or give --url.\n"
		emptyFingerprint = "mnemic-codegen: MNEMIC_TLS_FINGERPRINT is set but empty, which is no fingerprint"
	)
	for _, c := range []struct {
		name string
		env  map[string]string
		args []string
		says string
	}{
		{"no arguments", nil, nil, "--url (or MNEMIC_URL) and --out are required"},
		{"no --out", nil, []string{"--url", unreachable}, "--out is required"},
		{"an empty --out", nil, []string{"--url", unreachable, "--out", ""}, "mnemic-codegen: --out names no file"},
		{"no --url", nil, []string{"--out", out}, "--url (or MNEMIC_URL) is required"},
		{"an unknown option", nil, []string{"--url", unreachable, "--out", out, "--schema", "x"}, "-schema"},
		{"an argument", nil, []string{"--url", unreachable, "--out", out, "extra"}, `"extra"`},
		{"several databases into one file", nil, []string{"--url", unreachable, "--out", out, "--database", "a", "--database", "b"}, "mnemic-codegen: with several --database, --out must hold {database}."},
		{"a URL that does not parse", nil, []string{"--url", "http://db.example.com/shop", "--out", out}, "mnemic-codegen:"},
		{"a URL in MNEMIC_URL that does not parse", map[string]string{"MNEMIC_URL": "db.example.com"}, []string{"--out", out}, "mnemic-codegen: MNEMIC_URL: "},
		{"a CA file that cannot be read", nil, []string{"--url", unreachable, "--out", out, "--ca-file", filepath.Join(t.TempDir(), "none.pem")}, "--ca-file"},
		{"a CA file without a certificate", nil, []string{"--url", unreachable, "--out", out, "--ca-file", out + ".pem"}, "holds no PEM certificate"},
		{"a fingerprint that is none", nil, []string{"--url", unreachableTLS, "--out", out, "--fingerprint", "not-a-fingerprint"}, "--fingerprint"},
		{"a MNEMIC_TLS_FINGERPRINT that is no fingerprint", map[string]string{"MNEMIC_TLS_FINGERPRINT": "abc"}, []string{"--url", unreachableTLS, "--out", out}, "mnemic-codegen: MNEMIC_TLS_FINGERPRINT: "},
		{"a fingerprint with a tcp:// URL", nil, []string{"--url", unreachable, "--out", out, "--fingerprint", fingerprint}, "tcps://"},
		// One grammar reads every fingerprint, and the URL's, the option's and the variable's must name the same bytes
		// (conventions.md#certificate-fingerprints).
		{"a --fingerprint of pairs a space separates", nil, []string{"--url", unreachableTLS, "--out", out, "--fingerprint", strings.Repeat("ab ", 31) + "ab"}, "mnemic-codegen: --fingerprint: "},
		{"a --fingerprint ending in a colon", nil, []string{"--url", unreachableTLS, "--out", out, "--fingerprint", fingerprint + ":"}, "mnemic-codegen: --fingerprint: "},
		{"a --fingerprint naming other bytes than the URL's", nil, []string{"--url", fingerprinted, "--out", out, "--fingerprint", other}, "mnemic-codegen: --fingerprint names other bytes than the URL's fingerprint"},
		{"a MNEMIC_TLS_FINGERPRINT naming other bytes than the URL's", map[string]string{"MNEMIC_TLS_FINGERPRINT": other}, []string{"--url", fingerprinted, "--out", out}, "mnemic-codegen: MNEMIC_TLS_FINGERPRINT names other bytes than the URL's fingerprint"},
		{"a URL's fingerprint with a CA file", nil, []string{"--url", fingerprinted, "--out", out, "--ca-file", ca}, "--ca-file"},
		{"a URL's malformed fingerprint", nil, []string{"--url", unreachableTLS + "?fingerprint=" + fingerprint[2:], "--out", out}, "mnemic-codegen: --url: "},
		{"a fingerprint in a tcp:// URL", nil, []string{"--url", unreachable + "?fingerprint=" + fingerprint, "--out", out}, "mnemic-codegen: --url: "},
		{"an empty database", nil, []string{"--url", unreachable, "--out", out, "--database", ""}, "--database"},
		{"an empty collection", nil, []string{"--url", unreachable, "--out", out, "--collection", " "}, "--collection"},
		{"an empty namespace", nil, []string{"--url", unreachable, "--out", out, "--namespace", ""}, "--namespace"},
		{"a URL naming no database, without --database", nil, []string{"--url", "tcp://sa:secret@127.0.0.1:1/", "--out", out}, "names no database"},
		{"a URL whose database is white space, without --database", nil, []string{"--url", "tcp://sa:secret@127.0.0.1:1/%20", "--out", out}, "names no database"},
		{"a URL whose database is a no-break space, without --database", nil, []string{"--url", "tcp://sa:secret@127.0.0.1:1/%C2%A0", "--out", out}, "names no database"},
		{"a URL whose database is an ideographic space, without --database", nil, []string{"--url", "tcp://sa:secret@127.0.0.1:1/%E3%80%80", "--out", out}, "names no database"},
		{"a database of a no-break space", nil, []string{"--url", unreachable, "--out", out + "{database}", "--database", "\u00a0"}, "--database"},
		{"a namespace of a line separator", nil, []string{"--url", unreachable, "--out", out, "--namespace", "\u2028"}, "--namespace"},
		// A name is text: a value that is not strict UTF-8, as a POSIX argument may be, names no database, namespace or
		// collection.
		{"a database that is not UTF-8", nil, []string{"--url", unreachable, "--out", out + "{database}", "--database", "shop\xff"}, "mnemic-codegen: --database: "},
		{"a namespace that is not UTF-8", nil, []string{"--url", unreachable, "--out", out, "--namespace", "Shop\xff"}, "mnemic-codegen: --namespace: "},
		{"a collection that is not UTF-8", nil, []string{"--url", unreachable, "--out", out, "--collection", "[Shop].[Orders\xff]"}, "mnemic-codegen: --collection: "},
		// An option given is used as given, and its environment variable is not read: an empty or malformed value is
		// a usage error that names the option, whatever the variable holds.
		{"an empty --url, MNEMIC_URL aside", map[string]string{"MNEMIC_URL": unreachable}, []string{"--url", "", "--out", out}, "mnemic-codegen: --url is empty, which is no URL."},
		{"--url=, MNEMIC_URL aside", map[string]string{"MNEMIC_URL": unreachable}, []string{"--url=", "--out", out}, "mnemic-codegen: --url is empty, which is no URL."},
		{"a --url of white space, MNEMIC_URL aside", map[string]string{"MNEMIC_URL": unreachable}, []string{"--url", " ", "--out", out}, "mnemic-codegen: --url: "},
		{"a --url that does not parse, MNEMIC_URL aside", map[string]string{"MNEMIC_URL": unreachable}, []string{"--url", "db.example.com", "--out", out}, "mnemic-codegen: --url: "},
		{"a --url naming no database, MNEMIC_URL aside", map[string]string{"MNEMIC_URL": unreachable}, []string{"--url", "tcp://sa:secret@127.0.0.1:1/", "--out", out}, "mnemic-codegen: --url: the URL names no database"},
		{"an empty last --url", nil, []string{"--url", unreachable, "--url", "", "--out", out}, "mnemic-codegen: --url is empty, which is no URL."},
		{"an empty --fingerprint, MNEMIC_TLS_FINGERPRINT aside", map[string]string{"MNEMIC_TLS_FINGERPRINT": fingerprint}, []string{"--url", unreachableTLS, "--out", out, "--fingerprint", ""}, "mnemic-codegen: --fingerprint is empty, which is no fingerprint."},
		{"--fingerprint=, MNEMIC_TLS_FINGERPRINT aside", map[string]string{"MNEMIC_TLS_FINGERPRINT": fingerprint}, []string{"--url", unreachableTLS, "--out", out, "--fingerprint="}, "mnemic-codegen: --fingerprint is empty, which is no fingerprint."},
		{"a --fingerprint that is none, MNEMIC_TLS_FINGERPRINT aside", map[string]string{"MNEMIC_TLS_FINGERPRINT": fingerprint}, []string{"--url", unreachableTLS, "--out", out, "--fingerprint", "abc"}, "mnemic-codegen: --fingerprint: "},
		{"an empty last --fingerprint", nil, []string{"--url", unreachableTLS, "--out", out, "--fingerprint", fingerprint, "--fingerprint", ""}, "mnemic-codegen: --fingerprint is empty, which is no fingerprint."},
		{"an empty --fingerprint with a tcp:// URL", nil, []string{"--url", unreachable, "--out", out, "--fingerprint", ""}, "mnemic-codegen: --fingerprint is empty, which is no fingerprint."},
		// An environment variable is read when its option is left out, and used as given too: only an unset variable
		// is none, so one set but empty, white space or malformed is a usage error that names it.
		{"an empty MNEMIC_URL", map[string]string{"MNEMIC_URL": ""}, []string{"--out", out}, emptyURL},
		{"a MNEMIC_URL of white space", map[string]string{"MNEMIC_URL": " "}, []string{"--out", out}, "mnemic-codegen: MNEMIC_URL: "},
		{"a MNEMIC_URL of a tab", map[string]string{"MNEMIC_URL": "\t"}, []string{"--out", out}, "mnemic-codegen: MNEMIC_URL: "},
		{"a MNEMIC_URL of a no-break space", map[string]string{"MNEMIC_URL": "\u00a0"}, []string{"--out", out}, "mnemic-codegen: MNEMIC_URL: "},
		{"a MNEMIC_URL naming no database", map[string]string{"MNEMIC_URL": "tcp://sa:secret@127.0.0.1:1/"}, []string{"--out", out}, "mnemic-codegen: MNEMIC_URL: the URL names no database"},
		{"an empty MNEMIC_URL without --out", map[string]string{"MNEMIC_URL": ""}, nil, emptyURL},
		{"an empty MNEMIC_TLS_FINGERPRINT", map[string]string{"MNEMIC_TLS_FINGERPRINT": ""}, []string{"--url", unreachableTLS, "--out", out}, emptyFingerprint + ": unset it, or give --fingerprint.\n"},
		{"an empty MNEMIC_TLS_FINGERPRINT with a tcp:// URL", map[string]string{"MNEMIC_TLS_FINGERPRINT": ""}, []string{"--url", unreachable, "--out", out}, emptyFingerprint + ": unset it.\n"},
		{"an empty MNEMIC_TLS_FINGERPRINT with a CA file", map[string]string{"MNEMIC_TLS_FINGERPRINT": ""}, []string{"--url", unreachableTLS, "--out", out, "--ca-file", ca}, emptyFingerprint + ": unset it.\n"},
		{"an empty MNEMIC_TLS_FINGERPRINT beside an empty MNEMIC_URL", map[string]string{"MNEMIC_URL": "", "MNEMIC_TLS_FINGERPRINT": ""}, []string{"--out", out}, emptyURL},
		{"a MNEMIC_TLS_FINGERPRINT of a tab", map[string]string{"MNEMIC_TLS_FINGERPRINT": "\t"}, []string{"--url", unreachableTLS, "--out", out}, "mnemic-codegen: MNEMIC_TLS_FINGERPRINT: "},
		{"a MNEMIC_TLS_FINGERPRINT of a no-break space", map[string]string{"MNEMIC_TLS_FINGERPRINT": "\u00a0"}, []string{"--url", unreachableTLS, "--out", out}, "mnemic-codegen: MNEMIC_TLS_FINGERPRINT: "},
		{"a MNEMIC_TLS_FINGERPRINT that is no fingerprint with a tcp:// URL", map[string]string{"MNEMIC_TLS_FINGERPRINT": "abc"}, []string{"--url", unreachable, "--out", out}, "mnemic-codegen: MNEMIC_TLS_FINGERPRINT: "},
		{"a MNEMIC_TLS_FINGERPRINT one digit short", map[string]string{"MNEMIC_TLS_FINGERPRINT": fingerprint[1:]}, []string{"--url", unreachableTLS, "--out", out}, "mnemic-codegen: MNEMIC_TLS_FINGERPRINT: "},
		{"a MNEMIC_URL that is not UTF-8", map[string]string{"MNEMIC_URL": unreachable + "\xff"}, []string{"--out", out}, "mnemic-codegen: MNEMIC_URL: "},
		{"a MNEMIC_TLS_FINGERPRINT that is not UTF-8", map[string]string{"MNEMIC_TLS_FINGERPRINT": fingerprint[2:] + "\xff\xff"}, []string{"--url", unreachableTLS, "--out", out}, "mnemic-codegen: MNEMIC_TLS_FINGERPRINT: "},
		{"a --url that is not UTF-8", nil, []string{"--url", unreachable + "\xff", "--out", out}, "mnemic-codegen: --url: "},
		{"a --fingerprint that is not UTF-8", nil, []string{"--url", unreachableTLS, "--out", out, "--fingerprint", fingerprint[2:] + "\xff\xff"}, "mnemic-codegen: --fingerprint: "},
		{"an empty --fingerprint", nil, []string{"--url", unreachableTLS, "--out", out, "--fingerprint", ""}, "mnemic-codegen: --fingerprint is empty, which is no fingerprint."},
		{"a --fingerprint of white space", nil, []string{"--url", unreachableTLS, "--out", out, "--fingerprint", " "}, "--fingerprint"},
		{"a fingerprint in MNEMIC_TLS_FINGERPRINT of white space", map[string]string{"MNEMIC_TLS_FINGERPRINT": " "}, []string{"--url", unreachableTLS, "--out", out}, "mnemic-codegen: MNEMIC_TLS_FINGERPRINT: "},
		{"a fingerprint in MNEMIC_TLS_FINGERPRINT with a tcp:// URL", map[string]string{"MNEMIC_TLS_FINGERPRINT": fingerprint}, []string{"--url", unreachable, "--out", out}, "tcps://"},
		{"a collection of one name", nil, []string{"--url", unreachable, "--out", out, "--collection", "[Orders]"}, "--collection"},
		{"a collection whose namespace is not bracketed", nil, []string{"--url", unreachable, "--out", out, "--collection", "Shop.[Orders]"}, "--collection"},
		{"a collection of white space names", nil, []string{"--url", unreachable, "--out", out, "--collection", "[\u00a0].[Orders]"}, "--collection"},
		{"a collection that is no bracketed name", nil, []string{"--url", unreachable, "--out", out, "--collection", "Shop.Orders"}, "--collection"},
		{"a collection whose name does not close", nil, []string{"--url", unreachable, "--out", out, "--collection", "[Shop].[Orders"}, "--collection"},
		{"a collection of three names", nil, []string{"--url", unreachable, "--out", out, "--collection", "[a].[b].[c]"}, "--collection"},
		{"a collection with an empty name", nil, []string{"--url", unreachable, "--out", out, "--collection", "[Shop].[]"}, "--collection"},
		{"a fingerprint with a CA file", nil, []string{"--url", unreachableTLS, "--out", out, "--fingerprint", fingerprint, "--ca-file", ca}, "--ca-file"},
		{"a fingerprint in MNEMIC_TLS_FINGERPRINT with a CA file", map[string]string{"MNEMIC_TLS_FINGERPRINT": fingerprint}, []string{"--url", unreachableTLS, "--out", out, "--ca-file", ca}, "--ca-file"},
		{"a CA file with a tcp:// URL", nil, []string{"--url", unreachable, "--out", out, "--ca-file", ca}, "tcps://"},
		// An option given empty is used as given: an empty --ca-file is a file that cannot be read, and the tcp:// and
		// fingerprint rules hold for it as for any other, and an empty or malformed --package names no package.
		{"an empty CA file", nil, []string{"--url", unreachableTLS, "--out", out, "--ca-file", ""}, "mnemic-codegen: --ca-file names no file."},
		{"an empty CA file with a tcp:// URL", nil, []string{"--url", unreachable, "--out", out, "--ca-file", ""}, "mnemic-codegen: --ca-file names no file."},
		{"a fingerprint with an empty CA file", nil, []string{"--url", unreachableTLS, "--out", out, "--fingerprint", fingerprint, "--ca-file", ""}, "mnemic-codegen: --ca-file names no file."},
		{"an empty package", nil, []string{"--url", unreachable, "--out", out, "--package", ""}, "--package"},
		{"a package that is no identifier", nil, []string{"--url", unreachable, "--out", out, "--package", "my-models"}, "--package"},
		{"a package that is a keyword", nil, []string{"--url", unreachable, "--out", out, "--package", "func"}, "--package"},
		{"a package that is the blank identifier", nil, []string{"--url", unreachable, "--out", out, "--package", "_"}, "--package"},
		// Every option is written with two dashes, as in every client's generator, -h alone excepted, and --check and
		// --help take no value.
		{"options with one dash", nil, []string{"-url", unreachable, "-out", out}, "-url"},
		{"--out with one dash", nil, []string{"--url", unreachable, "-out", out}, "-out"},
		{"--check with one dash", nil, []string{"--url", unreachable, "--out", out, "-check"}, "-check"},
		{"--help with one dash", nil, []string{"-help"}, "-help"},
		{"an option with three dashes", nil, []string{"---url", unreachable, "--out", out}, "---url"},
		{"-h written with two dashes", nil, []string{"--h"}, "--h"},
		{"--check=false", nil, []string{"--url", unreachable, "--out", out, "--check=false"}, "--check"},
		{"--check=true", nil, []string{"--url", unreachable, "--out", out, "--check=true"}, "--check"},
		{"--check=", nil, []string{"--url", unreachable, "--out", out, "--check="}, "--check"},
		{"--help=true", nil, []string{"--help=true"}, "--help"},
		{"an option without its value at the end", nil, []string{"--out", out, "--url"}, "--url"},
		{"an option followed by another instead of its value", nil, []string{"--url", unreachable, "--out", "--check"}, "--out"},
		{"an argument after --", nil, []string{"--url", unreachable, "--out", out, "--", "extra"}, `"extra"`},
		{"a lone dash", nil, []string{"--url", unreachable, "--out", out, "-"}, `"-"`},
	} {
		t.Run(c.name, func(t *testing.T) {
			code, stdout, stderr := run(c.env, c.args...)
			if code != 2 || stdout != "" || !strings.Contains(stderr, c.says) {
				t.Fatalf("exit %d, stdout %q, stderr %q", code, stdout, stderr)
			}
		})
	}
	for _, help := range []string{"--help", "-h"} {
		code, stdout, stderr := run(nil, help)
		if code != 0 || !strings.HasPrefix(stdout, "Usage: mnemic-codegen") || stderr != "" ||
			!strings.Contains(stdout, "--fingerprint <hex>") || !strings.Contains(stdout, "MNEMIC_TLS_FINGERPRINT") {
			t.Fatalf("%s: exit %d, stdout %q, stderr %q", help, code, stdout, stderr)
		}
	}
	if _, err := os.Stat(out); !errors.Is(err, os.ErrNotExist) {
		t.Fatal("a usage error wrote a file")
	}
}

// TestARefusedOptionWinsOverHelp exits with 2 for every option given beside --help that the command refuses, an
// unknown one, one without its value and one whose value is malformed, as it would without --help, and prints the help
// with 0 when every option given is one the command takes: an option left out, and the environment, are not read.
func TestARefusedOptionWinsOverHelp(t *testing.T) {
	out := filepath.Join(t.TempDir(), "catalog.go")
	ca := authority(t)
	fingerprint := strings.Repeat("ab", 32)
	for _, help := range []string{"--help", "-h"} {
		for _, c := range []struct {
			name string
			args []string
			says string
		}{
			{"an unknown option", []string{"--bogus"}, "--bogus"},
			{"an option without its value", []string{"--out"}, "--out"},
			{"an option with one dash", []string{"-url", unreachable}, "-url"},
			{"--check with a value", []string{"--check=false"}, "--check"},
			{"a fingerprint that is none", []string{"--fingerprint", "nope"}, "--fingerprint"},
			{"an empty fingerprint", []string{"--fingerprint="}, "--fingerprint is empty"},
			{"an empty URL", []string{"--url="}, "--url is empty"},
			{"a URL that does not parse", []string{"--url", "http://db.example.com/shop"}, "--url"},
			{"a URL that names no database", []string{"--url", "tcp://sa:secret@127.0.0.1:1/"}, "names no database"},
			{"a collection not written [Namespace].[Name]", []string{"--collection", "Shop.Products"}, "--collection"},
			{"an empty database", []string{"--database", ""}, "--database"},
			{"a namespace of white space", []string{"--namespace", " "}, "--namespace"},
			{"an empty --out", []string{"--out", ""}, "--out names no file"},
			{"several databases into one file", []string{"--out", out, "--database", "a", "--database", "b"}, "{database}"},
			{"a package that is no identifier", []string{"--package", "my-models"}, "--package"},
			{"a CA file that cannot be read", []string{"--ca-file", filepath.Join(t.TempDir(), "none.pem")}, "--ca-file"},
			{"an empty CA file", []string{"--ca-file", ""}, "--ca-file names no file"},
			{"a fingerprint with a tcp:// URL", []string{"--url", unreachable, "--fingerprint", fingerprint}, "tcps://"},
			{"a CA file with a tcp:// URL", []string{"--url", unreachable, "--ca-file", ca}, "tcps://"},
			{"a fingerprint with a CA file", []string{"--fingerprint", fingerprint, "--ca-file", ca}, "--ca-file"},
			{"a fingerprint naming other bytes than the URL's", []string{"--url", unreachableTLS + "?fingerprint=" + fingerprint, "--fingerprint", strings.Repeat("cd", 32)}, "names other bytes"},
			{"a URL's fingerprint with a CA file", []string{"--url", unreachableTLS + "?fingerprint=" + fingerprint, "--ca-file", ca}, "--ca-file"},
		} {
			t.Run(help+" beside "+c.name, func(t *testing.T) {
				code, stdout, stderr := run(nil, append([]string{help}, c.args...)...)
				if code != 2 || stdout != "" || !strings.Contains(stderr, c.says) {
					t.Fatalf("exit %d, stdout %q, stderr %q", code, stdout, stderr)
				}
			})
		}
		for _, c := range []struct {
			name string
			env  map[string]string
			args []string
		}{
			{"alone", nil, nil},
			{"beside an empty MNEMIC_URL and MNEMIC_TLS_FINGERPRINT", map[string]string{"MNEMIC_URL": "", "MNEMIC_TLS_FINGERPRINT": ""}, nil},
			{"beside a MNEMIC_TLS_FINGERPRINT with a tcp:// URL", map[string]string{"MNEMIC_TLS_FINGERPRINT": fingerprint}, []string{"--url", unreachable}},
			{"beside a URL and no --out", nil, []string{"--url", unreachable}},
			{"beside --out and no URL", nil, []string{"--out", out, "--check"}},
			{"beside a fingerprint and no URL", nil, []string{"--fingerprint", fingerprint}},
			{"beside several databases and no --out", nil, []string{"--database", "a", "--database", "b"}},
			{"beside every option, well formed", nil, []string{"--url", unreachableTLS, "--out", filepath.Join(t.TempDir(), "{database}.go"), "--package", "models",
				"--database", "a", "--database", "b", "--namespace", "Shop", "--collection", "[Shop].[Products]", "--ca-file", ca, "--check"}},
		} {
			t.Run(help+" "+c.name, func(t *testing.T) {
				code, stdout, stderr := run(c.env, append([]string{help}, c.args...)...)
				if code != 0 || !strings.HasPrefix(stdout, "Usage: mnemic-codegen") || stderr != "" {
					t.Fatalf("exit %d, stdout %q, stderr %q", code, stdout, stderr)
				}
			})
		}
	}
	if _, err := os.Stat(out); !errors.Is(err, os.ErrNotExist) {
		t.Fatal("--help wrote a file")
	}
}

// TestAServerThatCannotBeReachedFails exits with 1, with the URL taken from MNEMIC_URL or given as --url=, and writes
// nothing. It reaches the server only past every usage rule, so it also shows what the command line and the
// environment give pass them: a variable whose option is given is never read, whatever it holds, and an unset
// MNEMIC_TLS_FINGERPRINT is no fingerprint.
func TestAServerThatCannotBeReachedFails(t *testing.T) {
	out := filepath.Join(t.TempDir(), "catalog.go")
	fingerprint := strings.Repeat("ab", 32)
	for _, c := range []struct {
		env  map[string]string
		args []string
	}{
		{map[string]string{"MNEMIC_URL": unreachable}, []string{"--out", out}},
		{map[string]string{"MNEMIC_URL": unreachable}, []string{"--out", out, "--check"}},
		{nil, []string{"--url=" + unreachable, "--out=" + out, "--namespace=Shop", "--check", "--check"}},
		{nil, []string{"--url", "tcp://sa:secret@127.0.0.1:1/other", "--url", unreachable, "--out", out, "--namespace", "-"}},
		{nil, []string{"--url", unreachableTLS, "--out", out}},
		{map[string]string{"MNEMIC_URL": unreachableTLS, "MNEMIC_TLS_FINGERPRINT": fingerprint}, []string{"--out", out}},
		{map[string]string{"MNEMIC_URL": unreachableTLS, "MNEMIC_TLS_FINGERPRINT": "ab" + strings.Repeat(":AB", 31)}, []string{"--out", out}},
		{map[string]string{"MNEMIC_URL": ""}, []string{"--url", unreachable, "--out", out}},
		{map[string]string{"MNEMIC_URL": " "}, []string{"--url", unreachable, "--out", out}},
		{map[string]string{"MNEMIC_URL": "db.example.com"}, []string{"--url", unreachable, "--out", out}},
		{map[string]string{"MNEMIC_TLS_FINGERPRINT": ""}, []string{"--url", unreachableTLS, "--out", out, "--fingerprint", fingerprint}},
		{map[string]string{"MNEMIC_TLS_FINGERPRINT": " "}, []string{"--url", unreachableTLS, "--out", out, "--fingerprint", fingerprint}},
		{map[string]string{"MNEMIC_TLS_FINGERPRINT": "abc"}, []string{"--url", unreachableTLS, "--out", out, "--fingerprint=" + fingerprint}},
		{map[string]string{"MNEMIC_URL": "", "MNEMIC_TLS_FINGERPRINT": ""}, []string{"--url", unreachableTLS, "--out", out, "--fingerprint", fingerprint}},
		// A fingerprint in the URL alone, or the same in the URL and the option or the variable, in any spelling.
		{nil, []string{"--url", unreachableTLS + "?fingerprint=" + fingerprint, "--out", out}},
		{nil, []string{"--url", unreachableTLS + "?fingerprint=" + fingerprint, "--out", out, "--fingerprint", strings.ToUpper(fingerprint)}},
		{map[string]string{"MNEMIC_TLS_FINGERPRINT": "AB" + strings.Repeat(":ab", 31)}, []string{"--url", unreachableTLS + "?fingerprint=" + fingerprint, "--out", out}},
		{map[string]string{"MNEMIC_URL": unreachableTLS + "?fingerprint=" + fingerprint}, []string{"--out", out}},
	} {
		code, stdout, stderr := run(c.env, c.args...)
		if code != 1 || stdout != "" || !strings.HasPrefix(stderr, "mnemic-codegen: ") || !strings.Contains(stderr, "127.0.0.1:1") {
			t.Fatalf("%q: exit %d, stdout %q, stderr %q", c.args, code, stdout, stderr)
		}
	}
	if _, err := os.Stat(out); !errors.Is(err, os.ErrNotExist) {
		t.Fatal("a failed run wrote a file")
	}
}

// TestTheCommandExitsWithMainsCode builds cmd/mnemic-codegen and runs it, so its process exit codes are Main's.
func TestTheCommandExitsWithMainsCode(t *testing.T) {
	binary := filepath.Join(t.TempDir(), "mnemic-codegen")
	if runtime.GOOS == "windows" {
		binary += ".exe"
	}
	build := exec.Command("go", "build", "-o", binary, "mnemic.io/go/cmd/mnemic-codegen")
	if output, err := build.CombinedOutput(); err != nil {
		t.Fatalf("building mnemic-codegen: %v\n%s", err, output)
	}
	out := filepath.Join(t.TempDir(), "x.go")
	// The process's own environment is read as os.LookupEnv reads it, so a variable set but empty is told apart from
	// an unset one.
	for _, c := range []struct {
		args []string
		env  []string
		code int
	}{
		{[]string{"--help"}, nil, 0},
		{[]string{"--url", unreachable, "--out", out}, nil, 1},
		{nil, nil, 2},
		{[]string{"--url", unreachableTLS, "--out", out}, nil, 1},
		{[]string{"--url", unreachableTLS, "--out", out}, []string{"MNEMIC_TLS_FINGERPRINT="}, 2},
		{[]string{"--url", unreachable, "--out", out}, []string{"MNEMIC_TLS_FINGERPRINT="}, 2},
		{[]string{"--url", unreachableTLS, "--out", out, "--fingerprint", strings.Repeat("ab", 32)}, []string{"MNEMIC_TLS_FINGERPRINT="}, 1},
		{[]string{"--out", out}, []string{"MNEMIC_URL=" + unreachable}, 1},
		{[]string{"--out", out}, []string{"MNEMIC_URL="}, 2},
		{[]string{"--url", unreachable, "--out", out}, []string{"MNEMIC_URL="}, 1},
	} {
		command := exec.Command(binary, c.args...)
		command.Env = append(environWithout("MNEMIC_URL", "MNEMIC_TLS_FINGERPRINT"), c.env...)
		err := command.Run()
		code := 0
		var exit *exec.ExitError
		if errors.As(err, &exit) {
			code = exit.ExitCode()
		} else if err != nil {
			t.Fatal(err)
		}
		if code != c.code {
			t.Fatalf("mnemic-codegen %v with %q exited with %d, not %d", c.args, c.env, code, c.code)
		}
	}
}

// environWithout is the test process's environment without the variables named, so a command run with it finds them
// unset: a variable set to the empty string is set.
func environWithout(names ...string) []string {
	return slices.DeleteFunc(os.Environ(), func(variable string) bool {
		name, _, _ := strings.Cut(variable, "=")
		return slices.Contains(names, name)
	})
}

// TestThePackageIsTheOutputFoldersName names the package after --out's folder when that is a package name, and
// catalog for a folder that is no identifier, a keyword or the blank identifier.
func TestThePackageIsTheOutputFoldersName(t *testing.T) {
	c := load(t)
	for _, want := range []struct{ folder, pkg string }{{"shop", "shop"}, {"Shop Models", "catalog"}, {"v2", "v2"}, {"2go", "catalog"},
		{"type", "catalog"}, {"_", "catalog"}} {
		generated, err := codegen.Generate(c, codegen.Options{Package: codegen.PackageFor(filepath.Join(t.TempDir(), want.folder, "catalog.go"))})
		if err != nil {
			t.Fatal(err)
		}
		if !strings.Contains(string(generated), "\npackage "+want.pkg+"\n") {
			t.Fatalf("%s: %s", want.folder, strings.SplitN(string(generated), "\n\n", 3)[1])
		}
	}
}
