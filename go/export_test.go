// SPDX-License-Identifier: Apache-2.0

package mnemic

// LeasedConn is the connection a lease holds, for the tests alone, which tell two leases' connections apart and end
// one under its lease; the package gives a lease's connection to nobody (conventions.md#connection-pools).
func LeasedConn(l *Lease) *Conn {
	return l.c
}

// CertificateFingerprintOf is the fingerprint of a DER certificate as a connection computes it from the certificate
// the server presents, for the tests alone, which hold it to the kit's fingerprints.json.
var CertificateFingerprintOf = certificateFingerprint

// TxConn is the connection a transaction runs on, for the tests alone.
func TxConn(tx *Tx) *Conn {
	return tx.c
}
