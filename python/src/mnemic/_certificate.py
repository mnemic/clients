# SPDX-License-Identifier: Apache-2.0
"""The certificate fingerprint, the one way the client names the key a TLS server presents, and what it reads of a
certificate's DER to check it, without I/O and with the standard library alone.

A fingerprint is the SHA-256 of the DER bytes of a certificate's `tbsCertificate.subjectPublicKeyInfo` exactly as the
certificate encodes them: the SPKI fingerprint of C. Evans, C. Palmer and R. Sleevi, RFC 7469, 2015, section 2.4 (see
the Python client decision's References). It names the key rather than one certificate, so a renewal that reissues the
key keeps it. The bytes are cut out of the certificate by walking its DER (RFC 5280, section 4.1), never by re-encoding
the key, which a library may write otherwise: an RSA AlgorithmIdentifier without its NULL, or a curve given by explicit
parameters, hashes as the certificate writes it.

The walk is bounded: every element it reads is DER (ITU-T X.690, section 10.1: a definite length in its shortest form)
and ends inside the element that holds it, the certificate is one element with nothing after it, and anything else
raises `ValueError`, never another exception, whatever bytes a server sends.
"""

from __future__ import annotations

import datetime as _dt
import hashlib
from typing import Final

__all__ = [
    "FINGERPRINT_LENGTH",
    "certificate_fingerprint",
    "certificate_validity",
    "fingerprint_text",
    "parse_fingerprint",
    "read_fingerprint",
    "subject_public_key_info",
]

FINGERPRINT_LENGTH: Final = 32
"""The bytes of a fingerprint, a SHA-256 hash."""

_HEX_DIGITS: Final = frozenset("0123456789abcdefABCDEF")
_SEQUENCE: Final = 0x30
_INTEGER: Final = 0x02
_VERSION: Final = 0xA0
"""The `[0] EXPLICIT` tag of a certificate's version, which a version 1 certificate leaves out."""
_UTC_TIME: Final = 0x17
_GENERALIZED_TIME: Final = 0x18
_MAX_LENGTH_BYTES: Final = 4
"""The most length bytes the walk reads, a length below 4 GiB: no certificate is longer."""


def read_fingerprint(text: str) -> bytes | None:
    """The 32 bytes the fingerprint `text` names, or `None` when it is none: 64 hexadecimal digits in either case, with
    an optional `:` between two pairs, and nothing else, so a space, a leading, trailing or doubled `:` and a `:` inside
    a pair are refused. Every fingerprint the client is given is read by this one grammar, in `TlsOptions`, in a URL's
    `fingerprint` parameter after percent-decoding and in the code generator's `--fingerprint` and
    `MNEMIC_TLS_FINGERPRINT`."""
    digits: list[str] = []
    index = 0
    while index < len(text):
        pair = text[index : index + 2]
        if len(digits) == FINGERPRINT_LENGTH or len(pair) != 2 or not all(digit in _HEX_DIGITS for digit in pair):
            return None
        digits.append(pair)
        index += 2
        if index < len(text) and text[index] == ":":
            index += 1
            if index == len(text):
                return None
    if len(digits) != FINGERPRINT_LENGTH:
        return None
    return bytes.fromhex("".join(digits))


def parse_fingerprint(text: str) -> bytes:
    """The 32 bytes the fingerprint `text` names by `read_fingerprint`'s grammar; `TypeError` for anything but a `str`,
    and `ValueError` for text of another form."""
    if not isinstance(text, str):
        raise TypeError(f"A certificate fingerprint is a str, not {type(text).__name__}.")
    fingerprint = read_fingerprint(text)
    if fingerprint is None:
        raise ValueError(
            "A certificate fingerprint is 64 hexadecimal digits, with an optional ':' between two pairs, "
            "the SHA-256 of the certificate's public key that the server logs."
        )
    return fingerprint


def fingerprint_text(fingerprint: bytes) -> str:
    """The canonical text of a fingerprint: its 64 hexadecimal digits in upper case, as the server logs it."""
    return fingerprint.hex().upper()


def _element(data: bytes, position: int, end: int, what: str) -> tuple[int, int, int]:
    """The DER element at `position`, which must end by `end`: its tag, where its contents start and where it ends."""
    if position + 2 > end:
        raise ValueError(f"The certificate ends inside its {what}.")
    tag = data[position]
    if tag & 0x1F == 0x1F:
        raise ValueError(f"The certificate's {what} has a tag in the high-tag-number form, which no certificate uses.")
    first = data[position + 1]
    start = position + 2
    if first < 0x80:
        length = first
    elif first == 0x80:
        raise ValueError(f"The certificate's {what} has an indefinite length, which DER does not allow.")
    else:
        count = first & 0x7F
        if count > _MAX_LENGTH_BYTES or start + count > end:
            raise ValueError(f"The certificate's {what} has a length the certificate cannot hold.")
        length = int.from_bytes(data[start : start + count], "big")
        if data[start] == 0 or length < 0x80:
            raise ValueError(f"The certificate's {what} writes its length in more bytes than DER allows.")
        start += count
    stop = start + length
    if stop > end:
        raise ValueError(f"The certificate's {what} runs past the element that holds it.")
    return tag, start, stop


def _fields(certificate: bytes) -> tuple[tuple[int, int], tuple[int, int]]:
    """Where the validity's contents and the whole `subjectPublicKeyInfo` lie in `certificate`, a DER X.509 certificate:
    `tbsCertificate` holds an optional `[0]` version, then its serial number, signature algorithm, issuer, validity,
    subject and key, in that order."""
    if not isinstance(certificate, (bytes, bytearray, memoryview)):
        raise TypeError(f"A certificate is DER bytes, not {type(certificate).__name__}.")
    data = bytes(certificate)
    tag, start, stop = _element(data, 0, len(data), "outer element")
    if tag != _SEQUENCE or stop != len(data):
        raise ValueError("The certificate is not one DER SEQUENCE with nothing after it.")
    tag, position, end = _element(data, start, stop, "tbsCertificate")
    if tag != _SEQUENCE:
        raise ValueError("The certificate's tbsCertificate is not a SEQUENCE.")
    tag, _, after = _element(data, position, end, "version")
    if tag == _VERSION:
        position = after
        tag, _, after = _element(data, position, end, "serial number")
    if tag != _INTEGER:
        raise ValueError("The certificate's tbsCertificate has no serial number where RFC 5280 puts it.")
    position = after
    spans: list[tuple[int, int, int]] = []
    for what in ("signature algorithm", "issuer", "validity", "subject", "subjectPublicKeyInfo"):
        tag, contents, after = _element(data, position, end, what)
        if tag != _SEQUENCE:
            raise ValueError(f"The certificate's {what} is not a SEQUENCE.")
        spans.append((position, contents, after))
        position = after
    _, validity_start, validity_end = spans[2]
    key_start, _, key_end = spans[4]
    return (validity_start, validity_end), (key_start, key_end)


def subject_public_key_info(certificate: bytes) -> bytes:
    """The DER bytes of the `subjectPublicKeyInfo` of `certificate`, a DER X.509 certificate, as the certificate encodes
    them; `ValueError` for anything that is not one DER certificate of RFC 5280's shape as far as its key."""
    _, (start, end) = _fields(certificate)
    return bytes(certificate[start:end])


def certificate_fingerprint(certificate: bytes) -> bytes:
    """The fingerprint of `certificate`, a DER X.509 certificate: the SHA-256 of its `subjectPublicKeyInfo` bytes as it
    encodes them, never of the whole certificate; `ValueError` as `subject_public_key_info` raises it."""
    return hashlib.sha256(subject_public_key_info(certificate)).digest()


def _time(data: bytes, position: int, end: int, what: str) -> tuple[_dt.datetime, int]:
    """A validity time at `position`: a UTCTime `YYMMDDHHMMSSZ`, its years 50 to 99 in the 1900s, or a GeneralizedTime
    `YYYYMMDDHHMMSSZ`, as RFC 5280 section 4.1.2.5 writes them, in UTC and in whole seconds."""
    tag, start, stop = _element(data, position, end, what)
    text = data[start:stop]
    if tag == _UTC_TIME and len(text) == 13:
        digits, year_digits = text[:12], 2
    elif tag == _GENERALIZED_TIME and len(text) == 15:
        digits, year_digits = text[:14], 4
    else:
        raise ValueError(f"The certificate's {what} is not a UTCTime or GeneralizedTime in whole seconds of UTC.")
    if text[-1:] != b"Z" or not digits.isdigit():
        raise ValueError(f"The certificate's {what} is not a UTCTime or GeneralizedTime in whole seconds of UTC.")
    year = int(digits[:year_digits])
    if year_digits == 2:
        year += 1900 if year >= 50 else 2000
    month, day, hour, minute, second = (int(digits[index : index + 2]) for index in range(year_digits, len(digits), 2))
    try:
        moment = _dt.datetime(year, month, day, hour, minute, second, tzinfo=_dt.UTC)
    except ValueError as error:
        raise ValueError(f"The certificate's {what} names no instant: {error}") from None
    return moment, stop


def certificate_validity(certificate: bytes) -> tuple[_dt.datetime, _dt.datetime]:
    """The notBefore and notAfter of `certificate`, a DER X.509 certificate, as UTC instants; `ValueError` for anything
    that is not one DER certificate of RFC 5280's shape as far as its key, or whose validity holds other times."""
    (start, end), _ = _fields(certificate)
    data = bytes(certificate)
    not_before, position = _time(data, start, end, "notBefore")
    not_after, position = _time(data, position, end, "notAfter")
    if position != end:
        raise ValueError("The certificate's validity holds more than its notBefore and notAfter.")
    return not_before, not_after
