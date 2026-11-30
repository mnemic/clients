# SPDX-License-Identifier: Apache-2.0
"""Every certificate of the kit's `fingerprints.json`: its fingerprint computed from its own DER, the SHA-256 of the
`subjectPublicKeyInfo` bytes as the certificate writes them, never of the whole certificate, and every truncation of it
refused rather than read as some other key."""

from __future__ import annotations

import hashlib
import ssl
from typing import Any

import pytest

from mnemic._certificate import certificate_fingerprint, certificate_validity, subject_public_key_info
from support.kit import load

KIT = load("fingerprints.json")["certificates"]


def _ids(entry: dict[str, Any]) -> str:
    return str(entry["name"])


def _der(entry: dict[str, Any]) -> bytes:
    return ssl.PEM_cert_to_DER_cert(entry["pem"])


@pytest.mark.parametrize("entry", KIT, ids=_ids)
def test_the_fingerprint_is_the_hash_of_the_certificates_own_key_bytes(entry: dict[str, Any]) -> None:
    der = _der(entry)
    assert certificate_fingerprint(der).hex().upper() == entry["fingerprint"]
    assert hashlib.sha256(der).hexdigest().upper() != entry["fingerprint"]


@pytest.mark.parametrize("entry", KIT, ids=_ids)
def test_the_key_and_the_validity_are_read_from_the_certificate_as_written(entry: dict[str, Any]) -> None:
    der = _der(entry)
    key = subject_public_key_info(der)
    assert key[0] == 0x30
    assert key in der
    not_before, not_after = certificate_validity(der)
    assert not_before < not_after


@pytest.mark.parametrize("entry", KIT, ids=_ids)
def test_every_truncation_of_the_certificate_is_refused(entry: dict[str, Any]) -> None:
    der = _der(entry)
    for length in range(len(der)):
        with pytest.raises(ValueError, match="certificate"):
            certificate_fingerprint(der[:length])


def test_the_renewed_pair_shares_its_fingerprint() -> None:
    renewed = {
        entry["name"]: certificate_fingerprint(_der(entry)) for entry in KIT if entry["name"].startswith("renewed")
    }
    assert len(renewed) == 2
    assert len(set(renewed.values())) == 1
