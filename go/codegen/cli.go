// SPDX-License-Identifier: Apache-2.0

package codegen

import (
	"bytes"
	"context"
	"crypto/tls"
	"crypto/x509"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"time"
	"unicode/utf8"

	mnemic "mnemic.io/go"
	"mnemic.io/go/internal/mql"
	"mnemic.io/go/protocol"
)

const usage = `Usage: mnemic-codegen --url <tcps://user:password@host:port/database> --out <file.go> [options]

Options:
  --url <url>             The server and database; MNEMIC_URL when left out.
  --out <file>            The file to write. With several --database, a path holding {database}.
  --package <name>        The file's package; the name of the folder --out names, or catalog.
  --database <name>       A database to generate instead of the URL's; repeat for several.
  --namespace <name>      Generate the collections, enums and named types of a namespace; repeat for several.
  --collection <name>     Generate a collection, such as [Shop].[Orders]; repeat for several.
  --fingerprint <hex>     The server certificate's fingerprint, as its startup log prints it; MNEMIC_TLS_FINGERPRINT when left out.
  --ca-file <file>        A PEM file of certificate authorities to trust besides the system's.
  --check                 Write nothing; exit 1 when a file is missing or differs from what the catalog generates.
  -h, --help              Show this help.

Without --namespace and --collection, every collection outside [Mnemic] is generated.`

// valued are the options that take a value, given as --name value or --name=value; --check and --help take none.
var valued = map[string]bool{"url": true, "out": true, "package": true, "database": true, "namespace": true,
	"collection": true, "fingerprint": true, "ca-file": true}

// arguments are a command line's options as it gives them: each valued option's values in order, and whether --check
// and --help were given.
type arguments struct {
	values      map[string][]string
	check, help bool
}

// given reports whether the command line gives the option name.
func (a *arguments) given(name string) bool {
	return len(a.values[name]) > 0
}

// last is the value the command line gives the option name last, the one it takes when given more than once.
func (a *arguments) last(name string) string {
	if values := a.values[name]; len(values) > 0 {
		return values[len(values)-1]
	}
	return ""
}

// parseArguments reads a command line as every client's generator reads it (conventions.md#code-generation): each
// option written with two dashes, -h alone excepted, a valued option followed by its value as the next argument or
// after a =, and --check and --help without a value. An unknown option, one written with one dash or three, a value
// on --check or --help, a valued option at the end or followed by another option instead of its value, and an
// argument that is no option, one after -- included, are usage errors. A value that begins with - and is more than
// the dash alone reads as an option, so it is taken only after a =, as in --out=-x.go.
func parseArguments(args []string) (*arguments, error) {
	a := &arguments{values: map[string][]string{}}
	for i := 0; i < len(args); i++ {
		arg := args[i]
		switch {
		case arg == "-h":
			a.help = true
			continue
		case arg == "--":
			if i+1 < len(args) {
				return nil, fmt.Errorf("mnemic-codegen takes no argument %q", args[i+1])
			}
			continue
		case !optionLike(arg):
			return nil, fmt.Errorf("mnemic-codegen takes no argument %q", arg)
		case !strings.HasPrefix(arg, "--"):
			return nil, fmt.Errorf("mnemic-codegen: unknown option %s; every option is written with two dashes, such as --url", arg)
		}
		name, value, hasValue := strings.Cut(arg[2:], "=")
		switch {
		case name == "check" || name == "help":
			if hasValue {
				return nil, fmt.Errorf("mnemic-codegen: --%s takes no value", name)
			}
			a.check = a.check || name == "check"
			a.help = a.help || name == "help"
		case valued[name]:
			if !hasValue {
				if i+1 >= len(args) || optionLike(args[i+1]) {
					return nil, fmt.Errorf("mnemic-codegen: --%s needs a value; one that begins with - is written --%s=value", name, name)
				}
				i++
				value = args[i]
			}
			a.values[name] = append(a.values[name], value)
		default:
			return nil, fmt.Errorf("mnemic-codegen: unknown option --%s", name)
		}
	}
	return a, nil
}

// optionLike reports whether an argument reads as an option: a - and anything after it.
func optionLike(arg string) bool {
	return len(arg) > 1 && arg[0] == '-'
}

// IsCurrent reports whether the file at path holds exactly generated.
func IsCurrent(path string, generated []byte) bool {
	existing, err := os.ReadFile(path)
	return err == nil && bytes.Equal(existing, generated)
}

// FromServer reads the catalog of the database cfg names and generates its Go source.
func FromServer(ctx context.Context, cfg *mnemic.Config, opts Options) ([]byte, error) {
	conn, err := mnemic.ConnectConfig(ctx, cfg)
	if err != nil {
		return nil, err
	}
	defer conn.Close()
	catalog, err := ReadCatalog(ctx, conn)
	if err != nil {
		return nil, err
	}
	return Generate(catalog, opts)
}

// authorities is the system's certificate authorities and, besides them, those of a PEM file (conventions.md#code-generation).
func authorities(path string) (*x509.CertPool, error) {
	data, err := os.ReadFile(path)
	if err != nil {
		return nil, err
	}
	roots, err := x509.SystemCertPool()
	if err != nil {
		roots = x509.NewCertPool()
	}
	if !roots.AppendCertsFromPEM(data) {
		return nil, fmt.Errorf("%s holds no PEM certificate", path)
	}
	return roots, nil
}

// PackageFor is the package of a file generated at out: the name of its folder when that is a package name of
// lower-case ASCII letters, digits and _, else catalog.
func PackageFor(out string) string {
	folder := filepath.Base(filepath.Dir(out))
	if folder != "." && folder != string(filepath.Separator) && isFolderPackage(folder) {
		return folder
	}
	return "catalog"
}

// isPackageName reports whether s can name a package: an identifier that is no keyword and not the blank identifier.
func isPackageName(s string) bool {
	return isIdentifier(s) && s != "_"
}

func isFolderPackage(s string) bool {
	if !isPackageName(s) {
		return false
	}
	for i, r := range s {
		if !(r == '_' || (r >= 'a' && r <= 'z') || (i > 0 && r >= '0' && r <= '9')) {
			return false
		}
	}
	return true
}

// emptyValue is the refusal of a value that is empty, what, given by its option or by its variable set to the empty
// string: it says which gave it and that it is empty, and a variable's refusal offers remedy, so a job whose secret
// expands to nothing is told that the variable is set but empty rather than how a value is written.
func emptyValue(source, what, remedy string) string {
	if strings.HasPrefix(source, "--") {
		return fmt.Sprintf("mnemic-codegen: %s is empty, which is %s.", source, what)
	}
	return fmt.Sprintf("mnemic-codegen: %s is set but empty, which is %s: %s.", source, what, remedy)
}

// Main runs mnemic-codegen with its arguments and returns the exit code: 0 done, 1 stale or failed, 2 a usage error.
// lookupEnv reads the environment as os.LookupEnv does, reporting whether a variable is set apart from its value.
// With --help it checks every option given as it would without it, so an option it refuses wins over the help with
// 2, and prints the help with 0 only once every one passed; it reads neither the options left out nor the environment
// then, so --help alone prints the help (conventions.md#code-generation).
func Main(ctx context.Context, args []string, lookupEnv func(string) (string, bool), stdout, stderr io.Writer) int {
	parsed, err := parseArguments(args)
	if err != nil {
		fmt.Fprintf(stderr, "%v.\n\n%s\n", err, usage)
		return 2
	}
	help := parsed.help
	if help {
		lookupEnv = func(string) (string, bool) { return "", false }
	}
	url, out, pkg, fingerprint, caFile := parsed.last("url"), parsed.last("out"), parsed.last("package"), parsed.last("fingerprint"), parsed.last("ca-file")
	databases, namespaces, collections := parsed.values["database"], parsed.values["namespace"], parsed.values["collection"]
	// An option given is used as given, empty included, and its environment variable is read only when it is left
	// out, its value used as given too: a variable set but empty or malformed is a usage error as the option's value
	// would be, and only an unset one means the option has no value (conventions.md#code-generation). A value's
	// source is the name its usage errors give.
	given := parsed.given
	urlSource, urlSet := "--url", given("url")
	if !urlSet {
		urlSource = "MNEMIC_URL"
		url, urlSet = lookupEnv(urlSource)
	}
	fingerprintSource, fingerprinted := "--fingerprint", given("fingerprint")
	if !fingerprinted {
		fingerprintSource = "MNEMIC_TLS_FINGERPRINT"
		fingerprint, fingerprinted = lookupEnv(fingerprintSource)
	}
	switch {
	case !help && !urlSet && !given("out"):
		fmt.Fprintf(stderr, "mnemic-codegen: --url (or MNEMIC_URL) and --out are required.\n\n%s\n", usage)
		return 2
	case !help && !urlSet:
		fmt.Fprintf(stderr, "mnemic-codegen: --url (or MNEMIC_URL) is required.\n\n%s\n", usage)
		return 2
	case urlSet && url == "":
		fmt.Fprintf(stderr, "%s\n\n%s\n", emptyValue(urlSource, "no URL", "set it to a URL, or give --url"), usage)
		return 2
	case !help && !given("out"):
		fmt.Fprintf(stderr, "mnemic-codegen: --out is required.\n\n%s\n", usage)
		return 2
	case given("out") && out == "":
		fmt.Fprintf(stderr, "mnemic-codegen: --out names no file.\n\n%s\n", usage)
		return 2
	}
	if given("package") && !isPackageName(pkg) {
		fmt.Fprintf(stderr, "mnemic-codegen: --package: %q is no package name, which is a Go identifier other than _ and the keywords.\n\n%s\n", pkg, usage)
		return 2
	}
	if given("out") && len(databases) > 1 && !strings.Contains(out, "{database}") {
		fmt.Fprintf(stderr, "mnemic-codegen: with several --database, --out must hold {database}.\n\n%s\n", usage)
		return 2
	}
	for _, option := range []struct {
		name   string
		values []string
	}{{"--database", databases}, {"--namespace", namespaces}, {"--collection", collections}} {
		// A name is strict UTF-8, so a value that is not, as a POSIX argument may be, names nothing either.
		for _, value := range option.values {
			switch {
			case !utf8.ValidString(value):
				fmt.Fprintf(stderr, "mnemic-codegen: %s: %q is not strict UTF-8, which every name is.\n\n%s\n", option.name, value, usage)
				return 2
			case protocol.IsBlank(value):
				fmt.Fprintf(stderr, "mnemic-codegen: %s names nothing.\n\n%s\n", option.name, usage)
				return 2
			}
		}
	}
	// Every collection is named [Namespace].[Name], each part bracketed by the bracket rule.
	for _, name := range collections {
		if parts, ok := mql.SplitQualified(name); !ok || len(parts) != 2 {
			fmt.Fprintf(stderr, "mnemic-codegen: --collection: %q is no collection's name, which is written [Namespace].[Name], "+
				"each name in brackets with each ] doubled.\n\n%s\n", name, usage)
			return 2
		}
	}
	// Without --help a URL is given here; with it, one left out has no scheme to check a fingerprint or a CA file
	// against.
	var base *mnemic.Config
	if urlSet {
		base, err = mnemic.ParseConfig(url)
		if err != nil {
			fmt.Fprintf(stderr, "mnemic-codegen: %s: %v\n", urlSource, err)
			return 2
		}
		if len(databases) == 0 && protocol.IsBlank(base.Database) {
			fmt.Fprintf(stderr, "mnemic-codegen: %s: the URL names no database: add one to it, or give --database.\n", urlSource)
			return 2
		}
	}
	// The URL's fingerprint parameter is a fingerprint too, which ParseConfig read by the same grammar.
	urlFingerprint := ""
	if base != nil {
		urlFingerprint = base.CertificateFingerprint
	}
	if fingerprinted {
		// An empty MNEMIC_TLS_FINGERPRINT is offered --fingerprint only where a fingerprint can be used, on a tcps://
		// URL without a CA file.
		if fingerprint == "" {
			remedy := "unset it"
			if base != nil && base.TLS && !given("ca-file") {
				remedy = "unset it, or give --fingerprint"
			}
			fmt.Fprintf(stderr, "%s\n\n%s\n", emptyValue(fingerprintSource, "no fingerprint", remedy), usage)
			return 2
		}
		named, err := mnemic.ParseFingerprint(fingerprint)
		if err != nil {
			fmt.Fprintf(stderr, "mnemic-codegen: %s: %v\n", fingerprintSource, err)
			return 2
		}
		if base != nil && !base.TLS {
			fmt.Fprintf(stderr, "mnemic-codegen: %s names a certificate fingerprint, which only a tcps:// URL presents.\n", fingerprintSource)
			return 2
		}
		// A fingerprint in the URL and another beside it must name the same bytes (conventions.md#certificate-fingerprints).
		if urlFingerprint != "" {
			if fromURL, _ := mnemic.ParseFingerprint(urlFingerprint); fromURL != named {
				fmt.Fprintf(stderr, "mnemic-codegen: %s names other bytes than the URL's fingerprint; give the same fingerprint in both, or one of them.\n", fingerprintSource)
				return 2
			}
		}
		if base != nil {
			base.CertificateFingerprint = fingerprint
		}
	}
	// A --ca-file given is used as given, so an empty one is refused as naming no file, as an empty --out is, rather
	// than with what reading a file of no name answers.
	if given("ca-file") {
		if caFile == "" {
			fmt.Fprintf(stderr, "mnemic-codegen: --ca-file names no file.\n\n%s\n", usage)
			return 2
		}
		roots, err := authorities(caFile)
		if err != nil {
			fmt.Fprintf(stderr, "mnemic-codegen: --ca-file: %v\n", err)
			return 2
		}
		switch {
		case base != nil && !base.TLS:
			fmt.Fprintln(stderr, "mnemic-codegen: --ca-file names authorities to verify a certificate by, which only a tcps:// URL presents.")
			return 2
		case fingerprinted:
			fmt.Fprintf(stderr, "mnemic-codegen: %s trusts one key in place of every authority, so it takes no --ca-file.\n", fingerprintSource)
			return 2
		case urlFingerprint != "":
			fmt.Fprintln(stderr, "mnemic-codegen: the URL's fingerprint trusts one key in place of every authority, so it takes no --ca-file.")
			return 2
		}
		if base != nil {
			base.TLSConfig = &tls.Config{MinVersion: tls.VersionTLS12, RootCAs: roots}
		}
	}
	if help {
		fmt.Fprintln(stdout, usage)
		return 0
	}
	targets := []string{base.Database}
	if len(databases) > 0 {
		targets = databases
	}
	stale := false
	for _, database := range targets {
		cfg := *base
		cfg.Database = database
		path := strings.ReplaceAll(out, "{database}", database)
		opts := Options{Package: pkg, Namespaces: namespaces, Collections: collections}
		if !given("package") {
			opts.Package = PackageFor(path)
		}
		timed, cancel := context.WithTimeout(ctx, 2*time.Minute)
		generated, err := FromServer(timed, &cfg, opts)
		cancel()
		if err != nil {
			var generation *Error
			if errors.As(err, &generation) {
				fmt.Fprintln(stderr, err)
			} else {
				fmt.Fprintf(stderr, "mnemic-codegen: %v\n", err)
			}
			return 1
		}
		if parsed.check {
			if !IsCurrent(path, generated) {
				fmt.Fprintf(stderr, "mnemic-codegen: %s is stale: the catalog generates other code. Run mnemic-codegen without --check.\n", path)
				stale = true
			}
			continue
		}
		if !IsCurrent(path, generated) {
			if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
				fmt.Fprintf(stderr, "mnemic-codegen: %v\n", err)
				return 1
			}
			if err := os.WriteFile(path, generated, 0o644); err != nil {
				fmt.Fprintf(stderr, "mnemic-codegen: %v\n", err)
				return 1
			}
		}
		fmt.Fprintf(stdout, "Wrote %s.\n", path)
	}
	if stale {
		return 1
	}
	return 0
}
