// SPDX-License-Identifier: Apache-2.0

package mnemic_test

import (
	"crypto/x509"
	"encoding/hex"
	"encoding/pem"
	"strings"
	"testing"

	mnemic "mnemic.io/go"
	"mnemic.io/go/internal/kit"
)

// TestKitFingerprints computes the fingerprint of every certificate of fingerprints.json from its DER, the SHA-256 of
// its subjectPublicKeyInfo as the certificate writes it: an RSA key without its NULL parameters, a curve spelled out
// by its parameters, a version 1 certificate and the two certificates of one renewal included, whatever x509 makes of
// them (conventions.md#certificate-fingerprints).
func TestKitFingerprints(t *testing.T) {
	var certificates struct {
		Certificates []struct {
			Name        string `json:"name"`
			PEM         string `json:"pem"`
			Fingerprint string `json:"fingerprint"`
		} `json:"certificates"`
	}
	kit.Read(t, "fingerprints.json", &certificates)
	if len(certificates.Certificates) == 0 {
		t.Fatal("fingerprints.json holds no certificate")
	}
	for _, c := range certificates.Certificates {
		t.Run(c.Name, func(t *testing.T) {
			block, rest := pem.Decode([]byte(c.PEM))
			if block == nil || block.Type != "CERTIFICATE" || len(strings.TrimSpace(string(rest))) != 0 {
				t.Fatalf("the PEM holds no one certificate")
			}
			got, ok := mnemic.CertificateFingerprintOf(block.Bytes)
			if !ok {
				t.Fatal("no fingerprint")
			}
			if text := strings.ToUpper(hex.EncodeToString(got[:])); text != c.Fingerprint {
				t.Fatalf("fingerprint %s, not %s", text, c.Fingerprint)
			}
			if _, err := x509.ParseCertificate(block.Bytes); err != nil {
				t.Logf("x509 refuses the certificate (%v), the walk reads its key's bytes all the same", err)
			}
		})
	}
}

// TestAFingerprintNeedsOneCertificate finds no fingerprint in what is not one DER certificate whose tbsCertificate
// reaches its subjectPublicKeyInfo: a truncated or extended certificate, a length past its element or written in more
// bytes than it needs, an indefinite length, and a tbsCertificate whose elements are of other kinds.
func TestAFingerprintNeedsOneCertificate(t *testing.T) {
	var certificates struct {
		Certificates []struct {
			Name string `json:"name"`
			PEM  string `json:"pem"`
		} `json:"certificates"`
	}
	kit.Read(t, "fingerprints.json", &certificates)
	block, _ := pem.Decode([]byte(certificates.Certificates[0].PEM))
	der := block.Bytes
	if der[0] != 0x30 || der[1] != 0x82 {
		t.Fatalf("the first certificate's length is not two bytes long: % X", der[:4])
	}
	with := func(edit func([]byte) []byte) []byte {
		return edit(append([]byte(nil), der...))
	}
	for name, b := range map[string][]byte{
		"nothing":                                     nil,
		"a tag alone":                                 {0x30},
		"a truncated certificate":                     der[:len(der)-1],
		"a byte after the certificate":                append(append([]byte(nil), der...), 0),
		"an INTEGER":                                  {0x02, 0x01, 0x01},
		"an empty SEQUENCE":                           {0x30, 0x00},
		"an indefinite length":                        with(func(b []byte) []byte { b[1] = 0x80; return b }),
		"a length in three bytes":                     with(func(b []byte) []byte { return append([]byte{0x30, 0x83, 0x00}, b[2:]...) }),
		"a short length in long form":                 {0x30, 0x81, 0x03, 0x30, 0x01, 0x00},
		"a tbsCertificate without its key":            {0x30, 0x0c, 0x30, 0x0a, 0xa0, 0x03, 0x02, 0x01, 0x02, 0x02, 0x01, 0x01, 0x30, 0x00},
		"a tbsCertificate whose serial is a SEQUENCE": {0x30, 0x0e, 0x30, 0x0c, 0x30, 0x00, 0x30, 0x00, 0x30, 0x00, 0x30, 0x00, 0x30, 0x00, 0x30, 0x00},
	} {
		if got, ok := mnemic.CertificateFingerprintOf(b); ok {
			t.Errorf("%s has the fingerprint %X", name, got)
		}
	}
}
