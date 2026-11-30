// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"crypto"
	"crypto/ecdsa"
	"crypto/ed25519"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/rsa"
	"crypto/sha256"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/asn1"
	"encoding/hex"
	"encoding/pem"
	"errors"
	"io"
	"math/big"
	"slices"
	"strings"
	"testing"
	"time"

	mnemic "mnemic.io/go"
	"mnemic.io/go/internal/kit"
	"mnemic.io/go/protocol"
)

// issued is a certificate for mnemic-server over key, with serial, valid from notBefore to notAfter: its TLS form, its
// fingerprint, the SHA-256 of its subjectPublicKeyInfo as x509 reads those bytes out of it, and the SHA-256 of the
// whole DER certificate, which names one certificate rather than its key.
type issued struct {
	certificate            tls.Certificate
	fingerprint, wholeCert string
}

func issue(t *testing.T, key crypto.Signer, serial int64, notBefore, notAfter time.Time) issued {
	t.Helper()
	template := &x509.Certificate{
		SerialNumber: big.NewInt(serial), Subject: pkix.Name{CommonName: "mnemic-server"},
		NotBefore: notBefore, NotAfter: notAfter, KeyUsage: x509.KeyUsageDigitalSignature,
		ExtKeyUsage: []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth, x509.ExtKeyUsageClientAuth},
	}
	der, err := x509.CreateCertificate(rand.Reader, template, template, key.Public(), key)
	if err != nil {
		t.Fatal(err)
	}
	parsed, err := x509.ParseCertificate(der)
	if err != nil {
		t.Fatal(err)
	}
	spki := sha256.Sum256(parsed.RawSubjectPublicKeyInfo)
	whole := sha256.Sum256(der)
	return issued{tls.Certificate{Certificate: [][]byte{der}, PrivateKey: key}, strings.ToUpper(hex.EncodeToString(spki[:])), hex.EncodeToString(whole[:])}
}

func newKey(t *testing.T) *ecdsa.PrivateKey {
	t.Helper()
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	return key
}

// selfSigned is a certificate for mnemic-server over a key of its own, valid from notBefore to notAfter.
func selfSigned(t *testing.T, notBefore, notAfter time.Time) issued {
	t.Helper()
	return issue(t, newKey(t), time.Now().UnixNano(), notBefore, notAfter)
}

// tlsServer answers each Connect over TLS with the certificate, requiring a client certificate when clientCA is set.
func tlsServer(t *testing.T, cert tls.Certificate, clientCA *x509.Certificate) string {
	t.Helper()
	cfg := &tls.Config{Certificates: []tls.Certificate{cert}, MinVersion: tls.VersionTLS12}
	if clientCA != nil {
		pool := x509.NewCertPool()
		pool.AddCert(clientCA)
		cfg.ClientAuth, cfg.ClientCAs = tls.RequireAndVerifyClientCert, pool
	}
	ln, err := tls.Listen("tcp", "127.0.0.1:0", cfg)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = ln.Close() })
	go func() {
		for {
			nc, err := ln.Accept()
			if err != nil {
				return
			}
			go func() {
				defer nc.Close()
				p := &peer{t: t, nc: nc, buf: make([]byte, 4096)}
				var reader protocol.FrameReader
				_ = nc.SetDeadline(time.Now().Add(5 * time.Second))
				for {
					n, err := nc.Read(p.buf)
					if err != nil {
						return
					}
					reader.Feed(p.buf[:n])
					if frame, ok, _ := reader.Next(); ok && frame.Opcode == protocol.OpConnect {
						id := uint32(frame.Body[0]) | uint32(frame.Body[1])<<8 | uint32(frame.Body[2])<<16 | uint32(frame.Body[3])<<24
						_, _ = nc.Write(kit.ConnectOk(id, 0, "1.0.0+tls"))
						_, _ = nc.Read(p.buf)
						return
					}
				}
			}()
		}
	}()
	return ln.Addr().String()
}

func tlsConfig(address, fingerprint string) *mnemic.Config {
	cfg, _ := mnemic.ParseConfig("tcps://app:secret@" + address + "/")
	cfg.CertificateFingerprint = fingerprint
	return cfg
}

// spelled is a fingerprint in lower case with a colon between every two pairs, another spelling of the same bytes.
func spelled(fingerprint string) string {
	var b strings.Builder
	for i := 0; i < len(fingerprint); i += 2 {
		if i > 0 {
			b.WriteByte(':')
		}
		b.WriteString(strings.ToLower(fingerprint[i : i+2]))
	}
	return b.String()
}

// TestFingerprintedTLS trusts a self-signed certificate by the fingerprint of its key within its validity period, given
// in the Config, in the URL alone or in both, and through a renewal that reissues the key; it refuses the whole
// certificate's SHA-256, a wrong fingerprint and an expired certificate with a *FingerprintError, a certificate without
// a fingerprint, and presents a client certificate for mutual TLS.
func TestFingerprintedTLS(t *testing.T) {
	now := time.Now()
	key := newKey(t)
	first := issue(t, key, 1, now.Add(-time.Hour), now.Add(time.Hour))
	address := tlsServer(t, first.certificate, nil)
	conn, err := mnemic.ConnectConfig(t.Context(), tlsConfig(address, first.fingerprint))
	if err != nil {
		t.Fatalf("the right fingerprint: %v", err)
	}
	_ = conn.Close()

	// The URL alone verifies the server: mnemic.Connect reads its fingerprint parameter.
	url := "tcps://app:secret@" + address + "/?fingerprint=" + first.fingerprint
	if conn, err = mnemic.Connect(t.Context(), url); err != nil {
		t.Fatalf("the URL's fingerprint: %v", err)
	}
	_ = conn.Close()
	both, err := mnemic.ParseConfig(url)
	if err != nil {
		t.Fatal(err)
	}
	both.CertificateFingerprint = spelled(first.fingerprint)
	if conn, err = mnemic.ConnectConfig(t.Context(), both); err != nil {
		t.Fatalf("the same fingerprint in the URL and the Config: %v", err)
	}
	_ = conn.Close()

	// A renewal reissues the key with a new serial number and a later validity period, so the fingerprint holds.
	renewed := issue(t, key, 2, now.Add(-time.Minute), now.Add(2*time.Hour))
	if renewed.fingerprint != first.fingerprint || renewed.wholeCert == first.wholeCert {
		t.Fatalf("the renewal's fingerprint %s and certificate hash %s, the first's %s and %s", renewed.fingerprint, renewed.wholeCert, first.fingerprint, first.wholeCert)
	}
	if conn, err = mnemic.ConnectConfig(t.Context(), tlsConfig(tlsServer(t, renewed.certificate, nil), first.fingerprint)); err != nil {
		t.Fatalf("the renewed certificate: %v", err)
	}
	_ = conn.Close()

	var fingerprintErr *mnemic.FingerprintError
	if _, err := mnemic.ConnectConfig(t.Context(), tlsConfig(address, first.wholeCert)); !errors.As(err, &fingerprintErr) {
		t.Fatalf("the whole certificate's SHA-256: %v", err)
	}
	wrong := []byte(first.fingerprint)
	if wrong[10] == '0' {
		wrong[10] = '1'
	} else {
		wrong[10] = '0'
	}
	if _, err := mnemic.ConnectConfig(t.Context(), tlsConfig(address, string(wrong))); !errors.As(err, &fingerprintErr) {
		t.Fatalf("a wrong fingerprint: %v", err)
	}
	if _, err := mnemic.ConnectConfig(t.Context(), tlsConfig(address, "")); err == nil {
		t.Fatal("a self-signed certificate was trusted without its fingerprint")
	}

	expired := selfSigned(t, now.Add(-2*time.Hour), now.Add(-time.Hour))
	if _, err := mnemic.ConnectConfig(t.Context(), tlsConfig(tlsServer(t, expired.certificate, nil), expired.fingerprint)); !errors.As(err, &fingerprintErr) {
		t.Fatalf("an expired certificate trusted by its fingerprint: %v", err)
	}

	client := selfSigned(t, now.Add(-time.Hour), now.Add(time.Hour))
	clientLeaf, _ := x509.ParseCertificate(client.certificate.Certificate[0])
	mutual := tlsServer(t, first.certificate, clientLeaf)
	cfg := tlsConfig(mutual, first.fingerprint)
	cfg.TLSConfig = &tls.Config{Certificates: []tls.Certificate{client.certificate}}
	conn, err = mnemic.ConnectConfig(t.Context(), cfg)
	if err != nil {
		t.Fatalf("mutual TLS: %v", err)
	}
	_ = conn.Close()
	if _, err := mnemic.ConnectConfig(t.Context(), tlsConfig(mutual, first.fingerprint)); err == nil {
		t.Fatal("mutual TLS without a client certificate connected")
	}
}

// TestAFingerprintedCertificateIsValidByTheTLSConfigsClock checks the validity period of a certificate trusted by its
// fingerprint by the TLSConfig's Time when it sets one, the clock Go's chain verification reads too, so a certificate
// valid at that time is trusted and one not yet valid then is refused with a *FingerprintError.
func TestAFingerprintedCertificateIsValidByTheTLSConfigsClock(t *testing.T) {
	now := time.Now()
	then := func() time.Time { return now.Add(-2 * time.Hour) }
	past := selfSigned(t, now.Add(-3*time.Hour), now.Add(-time.Hour))
	cfg := tlsConfig(tlsServer(t, past.certificate, nil), past.fingerprint)
	cfg.TLSConfig = &tls.Config{Time: then}
	conn, err := mnemic.ConnectConfig(t.Context(), cfg)
	if err != nil {
		t.Fatalf("a certificate valid by the TLSConfig's clock: %v", err)
	}
	_ = conn.Close()

	current := selfSigned(t, now.Add(-time.Hour), now.Add(time.Hour))
	cfg = tlsConfig(tlsServer(t, current.certificate, nil), current.fingerprint)
	cfg.TLSConfig = &tls.Config{Time: then}
	if _, err := mnemic.ConnectConfig(t.Context(), cfg); !errors.As(err, new(*mnemic.FingerprintError)) {
		t.Fatalf("a certificate not yet valid by the TLSConfig's clock: %v", err)
	}
}

// TestAKeyGoCannotUseFailsTheHandshake connects, by its fingerprint, to a server whose certificate holds a key Go's TLS
// library cannot use, one for each row of connecting.md's table: the kit's RSA key without the NULL parameters of its
// AlgorithmIdentifier, its curve given by explicit parameters and its RSASSA-PSS key, and, built here, an RSA key of
// 8193 bits, one of 1023 bits, and ECDSA keys on secp256k1 and brainpoolP256r1, named curves x509 does not read.
// crypto/tls refuses all but the small RSA key as it parses the certificates the server presents, before
// VerifyConnection runs, and that one when it checks the server's signature, after the fingerprint held. The connection
// fails with crypto/tls's own error, which connecting.md quotes, and never with a *FingerprintError.
func TestAKeyGoCannotUseFailsTheHandshake(t *testing.T) {
	type refusal struct {
		name, fingerprint string
		der               []byte
		key               crypto.Signer
		want              string
	}
	var certificates struct {
		Certificates []struct {
			Name        string `json:"name"`
			PEM         string `json:"pem"`
			Fingerprint string `json:"fingerprint"`
		} `json:"certificates"`
	}
	kit.Read(t, "fingerprints.json", &certificates)
	fromKit := map[string]string{
		"rsa-2048-without-null":          "tls: failed to parse certificate from server: x509: RSA key missing NULL parameters",
		"ecdsa-p256-explicit-parameters": "tls: failed to parse certificate from server: x509: invalid ECDSA parameters",
		"rsa-pss-3072":                   "tls: server's certificate contains an unsupported type of public key: <nil>",
	}
	var refusals []refusal
	for _, c := range certificates.Certificates {
		want, ok := fromKit[c.Name]
		if !ok {
			continue
		}
		delete(fromKit, c.Name)
		block, _ := pem.Decode([]byte(c.PEM))
		if block == nil {
			t.Errorf("%s: the PEM holds no certificate", c.Name)
			continue
		}
		// The server signs with a key of its own: the client refuses the certificate before it checks any signature.
		refusals = append(refusals, refusal{c.Name, c.Fingerprint, block.Bytes, newKey(t), want})
	}
	for name := range fromKit {
		t.Errorf("fingerprints.json holds no %s", name)
	}

	der, fingerprint := withKey(t, marshalKey(t, rsaKey(8193)))
	refusals = append(refusals, refusal{"rsa-8193", fingerprint, der, newKey(t),
		"tls: server sent certificate containing RSA key larger than 8192 bits"})
	// The server signs with the small key itself, whose size the client refuses before it reads the signature.
	small := rsaKey(1023)
	der, fingerprint = withKey(t, marshalKey(t, small))
	refusals = append(refusals, refusal{"rsa-1023", fingerprint, der, zeroSigner{small},
		"tls: invalid signature by the server certificate: crypto/rsa: 1023-bit keys are insecure (see https://go.dev/pkg/crypto/rsa#hdr-Minimum_key_size)"})
	for name, curve := range map[string]asn1.ObjectIdentifier{
		"ecdsa-secp256k1":       {1, 3, 132, 0, 10},
		"ecdsa-brainpoolP256r1": {1, 3, 36, 3, 3, 2, 8, 1, 1, 7},
	} {
		der, fingerprint := withKey(t, namedCurveKey(t, curve))
		refusals = append(refusals, refusal{name, fingerprint, der, newKey(t),
			"tls: failed to parse certificate from server: x509: unsupported elliptic curve"})
	}

	for _, r := range refusals {
		address := tlsServer(t, tls.Certificate{Certificate: [][]byte{r.der}, PrivateKey: r.key}, nil)
		_, err := mnemic.ConnectConfig(t.Context(), tlsConfig(address, r.fingerprint))
		switch {
		case err == nil:
			t.Errorf("%s: connected", r.name)
		case errors.As(err, new(*mnemic.FingerprintError)):
			t.Errorf("%s: refused by its fingerprint: %v", r.name, err)
		case !strings.Contains(err.Error(), r.want):
			t.Errorf("%s: %v, not %q", r.name, err, r.want)
		default:
			t.Logf("%s: %v", r.name, err)
		}
	}
}

// TestEveryKeyTheGuideNamesConnects connects, by its fingerprint, to a server over each key connecting.md names as one
// every Go release the client supports uses: RSA of 1024 bits, the fewest Go accepts, ECDSA on P-256, P-384 and P-521,
// and Ed25519. A real RSA key of 8192 bits, the most Go accepts, takes too long to generate for the Default tier, so
// its certificate is presented by a server that signs with a P-256 key: the key passes crypto/tls's size check, which
// one bit more fails (TestAKeyGoCannotUseFailsTheHandshake), and the handshake fails only at that signature.
func TestEveryKeyTheGuideNamesConnects(t *testing.T) {
	rsa1024, err := rsa.GenerateKey(rand.Reader, 1024)
	if err != nil {
		t.Fatal(err)
	}
	_, ed, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	keys := map[string]crypto.Signer{"rsa-1024": rsa1024, "ed25519": ed}
	curves := map[string]elliptic.Curve{"ecdsa-p256": elliptic.P256(), "ecdsa-p384": elliptic.P384(), "ecdsa-p521": elliptic.P521()}
	for name, curve := range curves {
		if keys[name], err = ecdsa.GenerateKey(curve, rand.Reader); err != nil {
			t.Fatal(err)
		}
	}
	now := time.Now()
	for name, key := range keys {
		cert := issue(t, key, 1, now.Add(-time.Hour), now.Add(time.Hour))
		conn, err := mnemic.ConnectConfig(t.Context(), tlsConfig(tlsServer(t, cert.certificate, nil), cert.fingerprint))
		if err != nil {
			t.Errorf("%s: %v", name, err)
			continue
		}
		_ = conn.Close()
	}

	der, fingerprint := withKey(t, marshalKey(t, rsaKey(8192)))
	address := tlsServer(t, tls.Certificate{Certificate: [][]byte{der}, PrivateKey: newKey(t)}, nil)
	const signature = "tls: certificate used with invalid signature algorithm"
	if _, err := mnemic.ConnectConfig(t.Context(), tlsConfig(address, fingerprint)); err == nil || !strings.Contains(err.Error(), signature) {
		t.Errorf("an RSA key of 8192 bits: %v, not %q", err, signature)
	}
}

// rsaKey is an RSA public key whose modulus, 2^bits - 1, has bits bits: x509 reads it and crypto/tls measures it, but it
// has no private half and signs nothing.
func rsaKey(bits int) *rsa.PublicKey {
	one := big.NewInt(1)
	return &rsa.PublicKey{N: new(big.Int).Sub(new(big.Int).Lsh(one, uint(bits)), one), E: 65537}
}

// zeroSigner holds only the public half of an RSA key and signs with zeros, which a client that refuses the key's size
// never reads.
type zeroSigner struct{ public *rsa.PublicKey }

func (s zeroSigner) Public() crypto.PublicKey { return s.public }

func (s zeroSigner) Sign(io.Reader, []byte, crypto.SignerOpts) ([]byte, error) {
	return make([]byte, s.public.Size()), nil
}

func marshalKey(t *testing.T, key crypto.PublicKey) []byte {
	t.Helper()
	spki, err := x509.MarshalPKIXPublicKey(key)
	if err != nil {
		t.Fatal(err)
	}
	return spki
}

// namedCurveKey is the subjectPublicKeyInfo of an ECDSA key on a named curve (RFC 5480, section 2.1.1), whose point is
// never read, since x509 refuses a curve it does not know first.
func namedCurveKey(t *testing.T, curve asn1.ObjectIdentifier) []byte {
	t.Helper()
	type algorithmIdentifier struct{ Algorithm, Curve asn1.ObjectIdentifier }
	point := make([]byte, 65)
	point[0] = 4
	spki, err := asn1.Marshal(struct {
		Algorithm algorithmIdentifier
		PublicKey asn1.BitString
	}{algorithmIdentifier{asn1.ObjectIdentifier{1, 2, 840, 10045, 2, 1}, curve}, asn1.BitString{Bytes: point, BitLength: 8 * len(point)}})
	if err != nil {
		t.Fatal(err)
	}
	return spki
}

// withKey is a certificate for mnemic-server, valid for the next hour, whose subjectPublicKeyInfo is spki, a key Go may
// hold in no type, and that key's fingerprint. It issues a certificate over a P-256 key and puts spki in that key's
// place within its tbsCertificate (RFC 5280, section 4.1), so its signature no longer verifies, which a certificate
// trusted by its fingerprint never needs.
func withKey(t *testing.T, spki []byte) ([]byte, string) {
	t.Helper()
	now := time.Now()
	issued := selfSigned(t, now.Add(-time.Hour), now.Add(time.Hour))
	var certificate struct{ TBS, Algorithm, Signature asn1.RawValue }
	if rest, err := asn1.Unmarshal(issued.certificate.Certificate[0], &certificate); err != nil || len(rest) != 0 {
		t.Fatalf("the issued certificate: %v", err)
	}
	// The fields of a tbsCertificate: version, serialNumber, signature, issuer, validity, subject, subjectPublicKeyInfo
	// and extensions.
	const keyField = 6
	var fields []byte
	rest := certificate.TBS.Bytes
	i := 0
	for ; len(rest) > 0; i++ {
		var field asn1.RawValue
		var err error
		if rest, err = asn1.Unmarshal(rest, &field); err != nil {
			t.Fatal(err)
		}
		if i == keyField {
			fields = append(fields, spki...)
		} else {
			fields = append(fields, field.FullBytes...)
		}
	}
	if i <= keyField {
		t.Fatalf("the issued tbsCertificate holds %d fields", i)
	}
	tbs := sequence(t, fields)
	fingerprint := sha256.Sum256(spki)
	der := sequence(t, slices.Concat(tbs, certificate.Algorithm.FullBytes, certificate.Signature.FullBytes))
	return der, strings.ToUpper(hex.EncodeToString(fingerprint[:]))
}

// sequence is the DER SEQUENCE of contents.
func sequence(t *testing.T, contents []byte) []byte {
	t.Helper()
	der, err := asn1.Marshal(asn1.RawValue{Class: asn1.ClassUniversal, Tag: asn1.TagSequence, IsCompound: true, Bytes: contents})
	if err != nil {
		t.Fatal(err)
	}
	return der
}
