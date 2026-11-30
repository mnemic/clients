// SPDX-License-Identifier: Apache-2.0

package mnemic

import (
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"strings"
)

// ParseFingerprint reads a server certificate's fingerprint by the one grammar of every fingerprint a client is given,
// in a Config, in a URL's fingerprint parameter and in MNEMIC_TLS_FINGERPRINT (conventions.md#certificate-fingerprints):
// 64 hexadecimal digits in either case, with an optional : between two pairs, and nothing else. A space, a leading or
// trailing :, two : in a row and a : inside a pair are refused.
func ParseFingerprint(fingerprint string) ([32]byte, error) {
	var out [32]byte
	written, i := 0, 0
	for i < len(fingerprint) {
		if written == len(out) || i+1 >= len(fingerprint) || !isHex(fingerprint[i]) || !isHex(fingerprint[i+1]) {
			return [32]byte{}, errors.New("mnemic: a certificate fingerprint is 64 hexadecimal digits, with an optional : between two pairs, and nothing else")
		}
		out[written] = unhex(fingerprint[i])<<4 | unhex(fingerprint[i+1])
		written, i = written+1, i+2
		if i < len(fingerprint) && fingerprint[i] == ':' {
			i++
			if i == len(fingerprint) {
				return [32]byte{}, errors.New("mnemic: a certificate fingerprint ends with a :, which only stands between two pairs of its digits")
			}
		}
	}
	if written != len(out) {
		return [32]byte{}, errors.New("mnemic: a certificate fingerprint is 64 hexadecimal digits, with an optional : between two pairs, and nothing else")
	}
	return out, nil
}

// fingerprintText is a fingerprint's canonical text, its 64 digits in upper case, as a server's startup log prints it.
func fingerprintText(fingerprint [32]byte) string {
	return strings.ToUpper(hex.EncodeToString(fingerprint[:]))
}

// certificateFingerprint is the fingerprint of a DER certificate: the SHA-256 of the DER bytes of its
// tbsCertificate.subjectPublicKeyInfo as the certificate encodes them, the SPKI fingerprint of C. Evans, C. Palmer and
// R. Sleevi, RFC 7469, 2015, section 2.4 (see go-client.md's References). The bytes are cut out of the certificate by
// walking its DER (RFC 5280, section 4.1), never by re-encoding the key: an RSA AlgorithmIdentifier without its NULL
// hashes as the certificate writes it. The walk judges no key, so it computes the fingerprint of every certificate of
// the kit's fingerprints.json, including those x509.ParseCertificate refuses, as the kit requires. On a connection it
// finds the bytes of x509.Certificate.RawSubjectPublicKeyInfo, since crypto/tls parses every certificate the server
// presents with x509, and refuses one x509 cannot parse, before VerifyConnection runs. It reports false for anything
// that is not one DER certificate of that shape.
func certificateFingerprint(der []byte) ([32]byte, bool) {
	spki, ok := subjectPublicKeyInfo(der)
	if !ok {
		return [32]byte{}, false
	}
	return sha256.Sum256(spki), true
}

// DER identifier octets the walk reads (ITU-T X.690, section 8.1.2).
const (
	derInteger  = 0x02
	derSequence = 0x30
	// derVersion is tbsCertificate's [0] EXPLICIT version, which a version 1 certificate leaves out.
	derVersion = 0xa0
)

// subjectPublicKeyInfo is the whole DER element of the certificate's subjectPublicKeyInfo: the element of its
// tbsCertificate after the optional [0] version, the serial number, the signature algorithm, the issuer, the validity
// and the subject. The certificate is one SEQUENCE with nothing after it, and nothing past subjectPublicKeyInfo is read.
func subjectPublicKeyInfo(der []byte) ([]byte, bool) {
	tag, _, certificate, rest, ok := readDER(der)
	if !ok || tag != derSequence || len(rest) != 0 {
		return nil, false
	}
	tag, _, tbs, _, ok := readDER(certificate)
	if !ok || tag != derSequence {
		return nil, false
	}
	if tag, _, _, tbs, ok = readDER(tbs); ok && tag == derVersion {
		tag, _, _, tbs, ok = readDER(tbs)
	}
	if !ok || tag != derInteger {
		return nil, false
	}
	// The signature algorithm, the issuer, the validity and the subject.
	for range 4 {
		if tag, _, _, tbs, ok = readDER(tbs); !ok || tag != derSequence {
			return nil, false
		}
	}
	tag, spki, _, _, ok := readDER(tbs)
	if !ok || tag != derSequence {
		return nil, false
	}
	return spki, true
}

// readDER reads the DER element b begins with (ITU-T X.690, sections 8.1 and 10.1): its one identifier octet, the whole
// element, its contents and what follows it. It refuses a tag number of the high-tag-number form, which no element the
// walk reads has, an indefinite length, a length written in more octets than it needs or in more than four, and a
// length past b's end.
func readDER(b []byte) (tag byte, element, contents, rest []byte, ok bool) {
	if len(b) < 2 || b[0]&0x1f == 0x1f {
		return 0, nil, nil, nil, false
	}
	header, length := 2, int(b[1])
	if b[1] >= 0x80 {
		octets := int(b[1] & 0x7f)
		if octets == 0 || octets > 4 || len(b) < 2+octets || b[2] == 0 {
			return 0, nil, nil, nil, false
		}
		length = 0
		for _, octet := range b[2 : 2+octets] {
			length = length<<8 | int(octet)
		}
		if length < 0x80 {
			return 0, nil, nil, nil, false
		}
		header += octets
	}
	if length > len(b)-header {
		return 0, nil, nil, nil, false
	}
	end := header + length
	return b[0], b[:end], b[header:end], b[end:], true
}
