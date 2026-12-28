# SPDX-License-Identifier: Apache-2.0
"""Connection URLs, certificate fingerprints and statement compilation: what a connection is told before it opens."""

from __future__ import annotations

import asyncio
import datetime as dt
import hashlib
import inspect
import logging
import socket
import ssl
import sys
from collections.abc import Callable
from typing import Final

import pytest

import mnemic
from mnemic._certificate import (
    certificate_fingerprint,
    certificate_validity,
    parse_fingerprint,
    read_fingerprint,
    subject_public_key_info,
)
from mnemic._options import ConnectOptions
from mnemic._secret import Secret
from mnemic._statement import compile_statement
from mnemic._tls import TlsOptions, build_context, trusted, verify_peer
from mnemic._url import HostPort, UrlError, parse_url, with_database
from mnemic.errors import ConnectionFailedError
from mnemic.protocol.connect import Features

# Defaults


def _defaults(function: object) -> dict[str, object]:
    return {
        name: parameter.default
        for name, parameter in inspect.signature(function).parameters.items()  # type: ignore[arg-type]
        if parameter.default is not inspect.Parameter.empty
    }


@pytest.mark.parametrize(
    "opener",
    [
        mnemic.connect,
        mnemic.Connection.connect,
        mnemic.AsyncConnection.connect,
        mnemic.ConnectionPool,
        mnemic.AsyncConnectionPool,
    ],
    ids=["connect", "Connection", "AsyncConnection", "ConnectionPool", "AsyncConnectionPool"],
)
def test_connections_start_from_the_conventions_defaults(opener: object) -> None:
    defaults = _defaults(opener)
    assert defaults["connect_timeout"] == 5.0
    assert defaults["connect_answer_timeout"] == 30.0
    assert defaults["heartbeat_interval"] == 20.0
    assert defaults["cancel_grace"] == 5.0
    assert defaults["cancel_row_bytes"] == 1024 * 1024
    assert defaults["max_unread_notifications"] == 1024


@pytest.mark.parametrize("pool", [mnemic.ConnectionPool, mnemic.AsyncConnectionPool], ids=["sync", "async"])
def test_pools_start_from_the_conventions_defaults(pool: object) -> None:
    defaults = _defaults(pool)
    assert defaults["max_size"] == 16
    assert defaults["idle_timeout"] == 300.0
    assert defaults["eviction_interval"] == 60.0
    assert defaults["acquire_timeout"] == 10.0
    assert defaults["health_check_bypass"] == 0.5
    assert defaults["health_check_timeout"] == 2.0
    assert defaults["reset_timeout"] == 5.0


def test_tls_and_retries_start_from_the_conventions_defaults() -> None:
    assert TlsOptions().handshake_timeout == 10.0
    policy = mnemic.RetryPolicy()
    assert (policy.attempts, policy.initial_delay, policy.max_delay) == (5, 0.02, 1.0)


@pytest.mark.parametrize("timeout", [0, -1.0])
def test_a_tls_handshake_bound_is_positive(timeout: float) -> None:
    with pytest.raises(ValueError, match="handshake"):
        TlsOptions(handshake_timeout=timeout)


# URLs (the kit's urls.json reads every accepted and refused URL; these cover what the client adds to it)


def test_url_decodes_every_part() -> None:
    address = parse_url("TCPS://al%40ice:p%3Ass%20w@db.example.com:5150/My%20Shop")
    assert address.tls
    assert (address.host, address.port) == ("db.example.com", 5150)
    assert (address.user, address.password, address.db_name) == ("al@ice", Secret("p:ss w"), "My Shop")


def test_credentials_absent_from_the_url_are_none() -> None:
    assert (parse_url("tcp://h:1/db").user, parse_url("tcp://h:1/db").password) == (None, None)
    assert (parse_url("tcp://u@h:1/db").user, parse_url("tcp://u@h:1/db").password) == ("u", None)
    assert parse_url("tcp://u:@h/db").password == Secret("")


def test_a_refused_url_is_a_value_error_naming_its_rule() -> None:
    with pytest.raises(ValueError, match="query") as refused:
        parse_url("tcp://h:1/db?x=1")
    assert isinstance(refused.value, UrlError)
    assert refused.value.rule == "query"


@pytest.mark.parametrize(
    "url",
    [
        pytest.param("tcp://u:p@h\udcff:1/db", id="host"),
        pytest.param("tcp://u:p@\ud800/db", id="host-alone"),
        pytest.param("tcp://u\udcff:p@h/db", id="user"),
        pytest.param("tcp://u:p\udcff@h/db", id="password"),
        pytest.param("tcp://u:p@h/d\udcff", id="database"),
    ],
)
def test_a_url_holding_a_lone_surrogate_is_no_utf_8_text(url: str) -> None:
    """A `str` can hold a lone surrogate, as the undecodable bytes of a POSIX argument or environment variable read with
    `surrogateescape` do, which no UTF-8 holds: each part of the URL is refused by the `utf8` rule, the host included,
    before a resolver sees it."""
    with pytest.raises(UrlError) as refused:
        parse_url(url)
    assert refused.value.rule == "utf8"


def test_a_database_holding_a_lone_surrogate_replaces_no_urls_own() -> None:
    with pytest.raises(UrlError) as refused:
        with_database("tcp://u:p@h:1/db", "d\udcff")
    assert refused.value.rule == "utf8"


def test_a_database_replaced_keeps_the_urls_fingerprint() -> None:
    fingerprint = "5C:8F" + "00" * 30
    url = f"tcps://u:p@h:1/db?fingerprint={fingerprint}"
    assert with_database(url, "other") == f"tcps://u:p@h:1/other?fingerprint={fingerprint}"
    assert parse_url(with_database(url, "")).fingerprint == bytes.fromhex("5C8F" + "00" * 30)
    assert with_database("tcps://u:p@h:1?fingerprint=" + "AB" * 32, "x") == "tcps://u:p@h:1/x?fingerprint=" + "AB" * 32


def test_a_url_without_a_query_names_no_fingerprint() -> None:
    assert parse_url("tcps://h/db").fingerprint is None


# Fingerprints (the kit's fingerprints.json holds the certificates; these cover the grammar and the walk's refusals)

_DIGEST = bytes(range(32))


@pytest.mark.parametrize(
    "text",
    [
        pytest.param(_DIGEST.hex().upper(), id="upper"),
        pytest.param(_DIGEST.hex(), id="lower"),
        pytest.param(":".join(f"{byte:02x}" for byte in _DIGEST), id="colons-between-every-pair"),
        pytest.param(_DIGEST.hex()[:8] + ":" + _DIGEST.hex()[8:], id="one-colon"),
        pytest.param(_DIGEST.hex()[:2].upper() + _DIGEST.hex()[2:], id="mixed-case"),
    ],
)
def test_a_fingerprint_is_64_hexadecimal_digits_with_an_optional_colon_between_pairs(text: str) -> None:
    assert parse_fingerprint(text) == read_fingerprint(text) == _DIGEST
    assert TlsOptions(fingerprint=text).digests == (_DIGEST,)


@pytest.mark.parametrize(
    "text",
    [
        pytest.param("", id="empty"),
        pytest.param("00" * 31, id="62-digits"),
        pytest.param("00" * 31 + "0", id="63-digits"),
        pytest.param("00" * 32 + "0", id="65-digits"),
        pytest.param("00" * 33, id="66-digits"),
        pytest.param("g" + "0" * 63, id="not-hexadecimal"),
        pytest.param(" ".join(["00"] * 32), id="spaces-between-pairs"),
        pytest.param(" " + "00" * 32, id="leading-space"),
        pytest.param("00" * 32 + "\n", id="trailing-newline"),
        pytest.param(":" + "00" * 32, id="leading-colon"),
        pytest.param("00" * 32 + ":", id="trailing-colon"),
        pytest.param("00::" + "00" * 31, id="two-colons"),
        pytest.param("0:0" + "00" * 31, id="colon-inside-a-pair"),
        pytest.param("-".join(["00"] * 32), id="dashes"),
        pytest.param(chr(0xFF10) * 64, id="fullwidth-digits"),
    ],
)
def test_a_fingerprint_of_another_form_is_refused(text: str) -> None:
    assert read_fingerprint(text) is None
    with pytest.raises(ValueError, match="64 hexadecimal digits"):
        parse_fingerprint(text)
    with pytest.raises(ValueError, match="64 hexadecimal digits"):
        TlsOptions(fingerprint=text)


def test_a_fingerprint_is_text() -> None:
    with pytest.raises(TypeError, match="str"):
        parse_fingerprint(_DIGEST)  # type: ignore[arg-type]


def test_a_fingerprint_replaces_chain_validation_and_refuses_trust_beside_it() -> None:
    with pytest.raises(ValueError, match="fingerprint takes the place of the authorities, so it cannot be combined"):
        TlsOptions(fingerprint="00" * 32, ca_file="ca.pem")
    own = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    own.minimum_version = ssl.TLSVersion.TLSv1_2
    with pytest.raises(ValueError, match="fingerprint takes the place of the authorities, so it cannot be combined"):
        TlsOptions(fingerprint="00" * 32, context=own)
    context = build_context(TlsOptions(fingerprint="00" * 32))
    assert context.verify_mode is ssl.CERT_NONE
    assert context.minimum_version is ssl.TLSVersion.TLSv1_2
    assert context.maximum_version is ssl.TLSVersion.TLSv1_3


def test_default_context_verifies_the_chain_and_the_host() -> None:
    context = build_context(TlsOptions())
    assert context.verify_mode is ssl.CERT_REQUIRED
    assert context.check_hostname
    assert context.minimum_version is ssl.TLSVersion.TLSv1_2
    assert context.maximum_version is ssl.TLSVersion.TLSv1_3


def test_context_allowing_old_tls_or_no_verification_is_refused() -> None:
    old = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    old.minimum_version = ssl.TLSVersion.MINIMUM_SUPPORTED
    with pytest.raises(ValueError, match=r"TLS 1\.2"):
        TlsOptions(context=old)
    unverified = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    unverified.minimum_version = ssl.TLSVersion.TLSv1_2
    unverified.check_hostname = False
    unverified.verify_mode = ssl.CERT_NONE
    with pytest.raises(ValueError, match="verifies its server"):
        TlsOptions(context=unverified)


def test_the_urls_fingerprint_is_trusted_alone_or_beside_the_same_one() -> None:
    url = parse_url("tcps://h/db?fingerprint=" + _DIGEST.hex())
    alone = trusted(None, url.fingerprints)
    assert alone is not None
    assert alone.digests == (_DIGEST,)
    given = TlsOptions(server_name="db.internal", handshake_timeout=3.0, client_certificate="client.pem")
    merged = trusted(given, url.fingerprints)
    assert merged is not None
    assert merged.digests == (_DIGEST,)
    assert (merged.server_name, merged.handshake_timeout, merged.client_certificate) == (
        "db.internal",
        3.0,
        "client.pem",
    )
    same = TlsOptions(fingerprint=":".join(f"{byte:02X}" for byte in _DIGEST))
    assert trusted(same, url.fingerprints) is same
    assert trusted(given, ()) is given
    assert trusted(None, ()) is None


def test_a_connection_to_a_listed_server_checks_that_servers_name_and_fingerprint() -> None:
    other = bytes(range(32))
    url = "tcps://app:secret@db1,db2/shop?fingerprint=" + _DIGEST.hex()
    told = HostPort("db9.internal", 7001)

    by_fingerprint = ConnectOptions(parse_url(url)).toward(told, fingerprint=other)
    assert (by_fingerprint.address.host, by_fingerprint.address.port) == told
    assert by_fingerprint.address.tls
    assert not by_fingerprint.address.others
    assert set(by_fingerprint.tls_options.digests) == {_DIGEST, other}
    assert by_fingerprint.tls_options.server_name is None
    # What one server is trusted by holds for that one alone.
    assert ConnectOptions(parse_url(url)).toward(told, fingerprint=None).tls_options.digests == (_DIGEST,)

    named = TlsOptions(server_name="db.example", handshake_timeout=3.0)
    by_authority = ConnectOptions(parse_url("tcps://app:secret@db1,db2/shop"), tls=named)
    trust = by_authority.toward(told, fingerprint=other).tls_options
    assert (trust.server_name, trust.handshake_timeout, trust.digests) == ("db.example", 3.0, ())


def test_a_watch_is_a_connection_of_the_server_alone() -> None:
    options = ConnectOptions(parse_url("tcp://app:secret@db1/shop?set.kit.a=1"), heartbeat_interval=20.0)
    watch = options.toward(HostPort("db1", 7000), fingerprint=None, watch=True)
    assert (watch.address.db_name, watch.session_parameters, watch.heartbeat_interval) == ("", (), None)
    assert (options.address.db_name, len(list(options.session_parameters))) == ("shop", 1)
    elsewhere = options.toward(HostPort("db1", 7000), fingerprint=None, served_here=False)
    assert Features.SERVED_HERE in watch.features
    assert Features.SERVED_HERE not in elsewhere.features


_OTHER_BYTES = "URL's fingerprint and the TLS options' fingerprint are different"
"""What the combination rule says of two fingerprints, which names the URL's as one of them."""


def _beside_the_urls(own: str) -> str:
    """What the combination rule says of a URL's fingerprint beside the application's own trust, which names both."""
    return f"URL's fingerprint takes the place of the authorities, so the TLS options take no {own}"


def test_the_urls_fingerprint_refuses_other_bytes_or_trust_of_the_applications_own() -> None:
    url = parse_url("tcps://h/db?fingerprint=" + _DIGEST.hex())
    with pytest.raises(ValueError, match=_OTHER_BYTES):
        trusted(TlsOptions(fingerprint="00" * 32), url.fingerprints)
    with pytest.raises(ValueError, match=_beside_the_urls("ca_file")):
        trusted(TlsOptions(ca_file="authority.pem"), url.fingerprints)
    own = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    own.minimum_version = ssl.TLSVersion.TLSv1_2
    with pytest.raises(ValueError, match=_beside_the_urls("context")):
        trusted(TlsOptions(context=own), url.fingerprints)


_URL = "tcps://sa:pw@127.0.0.1:1/db?fingerprint=" + _DIGEST.hex()

_Opener = Callable[[TlsOptions, Callable[[], None]], object]

_SOCKET: Final = socket.socket


def _refuse(*_: object, **__: object) -> object:
    raise AssertionError("a socket was opened for a refused fingerprint")


class _NoSocket(type):
    """The type `socket.socket` is while the ban holds: making a socket fails the test, while a socket made before it,
    such as the event loop's own self-pipe, is still a socket, so the loop's `isinstance` checks keep working."""

    def __instancecheck__(cls, instance: object) -> bool:
        return isinstance(instance, _SOCKET)

    def __call__(cls, *arguments: object, **keywords: object) -> object:
        return _refuse(*arguments, **keywords)


def _connect(tls: TlsOptions, no_sockets: Callable[[], None]) -> object:
    no_sockets()
    return mnemic.connect(_URL, tls=tls)


def _connect_async(tls: TlsOptions, no_sockets: Callable[[], None]) -> object:
    async def run() -> object:
        # The event loop makes sockets of its own as it starts, so the ban begins once it runs.
        no_sockets()
        return await mnemic.AsyncConnection.connect(_URL, tls=tls)

    return asyncio.run(run())


def _pool(tls: TlsOptions, no_sockets: Callable[[], None]) -> object:
    no_sockets()
    return mnemic.ConnectionPool(_URL, tls=tls)


def _async_pool(tls: TlsOptions, no_sockets: Callable[[], None]) -> object:
    no_sockets()
    return mnemic.AsyncConnectionPool(_URL, tls=tls)


@pytest.mark.parametrize(
    "opener",
    [_connect, _connect_async, _pool, _async_pool],
    ids=["connect", "AsyncConnection", "ConnectionPool", "AsyncConnectionPool"],
)
@pytest.mark.parametrize(
    ("tls", "message"),
    [
        pytest.param(TlsOptions(fingerprint="00" * 32), _OTHER_BYTES, id="other-bytes"),
        pytest.param(TlsOptions(ca_file="authority.pem"), _beside_the_urls("ca_file"), id="ca-file"),
    ],
)
def test_a_refused_combination_opens_no_socket(
    opener: _Opener, tls: TlsOptions, message: str, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    """The refusal comes before any socket, and the ban that proves it disturbs nothing else: no event loop logs an
    error about its own sockets."""

    def no_sockets() -> None:
        monkeypatch.setattr(socket, "socket", _NoSocket("socket", (), {}))
        monkeypatch.setattr(socket, "getaddrinfo", _refuse)
        monkeypatch.setattr(socket, "create_connection", _refuse)

    with pytest.raises(ValueError, match=message):
        opener(tls, no_sockets)
    assert [record.getMessage() for record in caplog.records if record.levelno >= logging.ERROR] == []


def _length(length: int) -> bytes:
    """A definite length in DER's shortest form (X.690 section 10.1), so no case below is refused for its length's
    form unless it says so."""
    if length < 0x80:
        return bytes((length,))
    encoded = length.to_bytes((length.bit_length() + 7) // 8, "big")
    return bytes((0x80 | len(encoded),)) + encoded


def _element(tag: int, content: bytes) -> bytes:
    return bytes((tag,)) + _length(len(content)) + content


_KEY = _element(0x30, _element(0x30, _element(0x06, b"\x2b\x65\x70")) + _element(0x03, b"\x00" + b"\x01" * 32))
_VALIDITY = _element(0x30, _element(0x17, b"240101000000Z") + _element(0x18, b"20300101000000Z"))
"""The validity of `_GOOD`."""


def _der_certificate(not_before: bytes, not_after: bytes, *, version: bool = True) -> bytes:
    """A DER certificate as far as the walk reads it: its version, serial, signature algorithm, issuer, validity,
    subject and key, and extensions after them, then a signature algorithm and a signature that no check reads."""
    validity = _element(0x30, _element(0x17, not_before) + _element(0x18, not_after))
    tbs = _element(
        0x30,
        (_element(0xA0, _element(0x02, b"\x02")) if version else b"")
        + _element(0x02, b"\x01")
        + _element(0x30, b"")
        + _element(0x30, b"")
        + validity
        + _element(0x30, b"")
        + _KEY
        + _element(0xA3, _element(0x30, b"")),
    )
    return _element(0x30, tbs + _element(0x30, b"") + _element(0x03, b"\x00"))


_GOOD = _der_certificate(b"240101000000Z", b"20300101000000Z")


def test_validity_reads_utc_and_generalized_times() -> None:
    certificate = _der_certificate(b"491231235959Z", b"20500101000000Z")
    not_before, not_after = certificate_validity(certificate)
    assert not_before == dt.datetime(2049, 12, 31, 23, 59, 59, tzinfo=dt.UTC)
    assert not_after == dt.datetime(2050, 1, 1, tzinfo=dt.UTC)
    assert certificate_validity(_der_certificate(b"500101000000Z", b"20500101000000Z"))[0].year == 1950


_NOT_A_TIME = "notBefore is not a UTCTime or GeneralizedTime in whole seconds of UTC"


@pytest.mark.parametrize(
    ("time", "reason"),
    [
        pytest.param(b"4912312359Z", _NOT_A_TIME, id="no-seconds"),
        pytest.param(b"491231235959+0100", _NOT_A_TIME, id="offset"),
        pytest.param(b"491231235959.5Z", _NOT_A_TIME, id="fraction"),
        pytest.param(b"4912312359590", _NOT_A_TIME, id="no-z"),
        pytest.param(b"49123123595 Z", _NOT_A_TIME, id="space"),
        pytest.param(b"491331235959Z", "notBefore names no instant", id="month-13"),
        pytest.param(b"\xff91231235959Z", _NOT_A_TIME, id="not-ascii"),
    ],
)
def test_a_validity_time_of_another_form_is_refused(time: bytes, reason: str) -> None:
    with pytest.raises(ValueError, match=reason):
        certificate_validity(_der_certificate(time, b"20500101000000Z"))


def test_the_walk_takes_the_key_after_the_subject_with_or_without_a_version() -> None:
    assert subject_public_key_info(_GOOD) == _KEY
    assert subject_public_key_info(_der_certificate(b"240101000000Z", b"20300101000000Z", version=False)) == _KEY
    assert certificate_fingerprint(_GOOD) == hashlib.sha256(_KEY).digest()


def _edited(old: bytes, new: bytes) -> bytes:
    """`_GOOD` with one part of its tbsCertificate replaced, every length around it written to fit."""
    content = _tbs_content()
    assert content.count(old) == 1, old
    return _element(0x30, _element(0x30, content.replace(old, new)) + _element(0x30, b"") + _element(0x03, b"\x00"))


def _tbs_content() -> bytes:
    """The content of `_GOOD`'s tbsCertificate, which `_edited` edits."""
    return (
        _element(0xA0, _element(0x02, b"\x02"))
        + _element(0x02, b"\x01")
        + _element(0x30, b"")
        + _element(0x30, b"")
        + _VALIDITY
        + _element(0x30, b"")
        + _KEY
        + _element(0xA3, _element(0x30, b""))
    )


_PAST_ITS_PARENT = "runs past the element that holds it"
_NOT_DER_LENGTH = "writes its length in more bytes than DER allows"
_NOT_ONE_SEQUENCE = "certificate is not one DER SEQUENCE with nothing after it"


@pytest.mark.parametrize(
    ("certificate", "reason"),
    [
        pytest.param(b"", "ends inside its outer element", id="empty"),
        pytest.param(b"\x30", "ends inside its outer element", id="a-tag-alone"),
        pytest.param(b"\x31" + _GOOD[1:], _NOT_ONE_SEQUENCE, id="a-set-not-a-sequence"),
        pytest.param(_GOOD + b"\x00", _NOT_ONE_SEQUENCE, id="trailing-bytes"),
        pytest.param(b"\x30\x80" + _GOOD[2:] + b"\x00\x00", "has an indefinite length", id="indefinite-length"),
        pytest.param(
            b"\x30\x82\x00" + bytes((len(_GOOD) - 2,)) + _GOOD[2:], _NOT_DER_LENGTH, id="a-length-with-a-leading-zero"
        ),
        pytest.param(b"\x30\x81\x05\x02\x01\x01\x30\x00", _NOT_DER_LENGTH, id="a-long-length-for-a-short-one"),
        pytest.param(
            b"\x30\x85\x00\x00\x00\x00\x05" + b"\x00" * 5,
            "a length the certificate cannot hold",
            id="five-length-bytes",
        ),
        pytest.param(b"\x30\x84\xff\xff\xff\xff", _PAST_ITS_PARENT, id="a-length-past-the-end"),
        pytest.param(b"\x30\x02\x30\x05", f"tbsCertificate {_PAST_ITS_PARENT}", id="a-child-past-its-parent"),
        pytest.param(b"\x30\x03\x1f\x81\x00", "high-tag-number form", id="a-high-tag-number"),
        pytest.param(
            _element(0x30, _element(0x02, b"\x01")), "tbsCertificate is not a SEQUENCE", id="tbs-not-a-sequence"
        ),
        pytest.param(
            _edited(_element(0x02, b"\x01"), _element(0x04, b"\x01")), "has no serial number", id="no-serial-number"
        ),
        pytest.param(
            _edited(_KEY, b"\x31" + _KEY[1:]), "subjectPublicKeyInfo is not a SEQUENCE", id="a-key-that-is-no-sequence"
        ),
        pytest.param(
            _edited(_KEY + _element(0xA3, _element(0x30, b"")), b""),
            "ends inside its subjectPublicKeyInfo",
            id="no-key",
        ),
    ],
)
def test_malformed_der_is_refused_never_misread(certificate: bytes, reason: str) -> None:
    """Every element the walk reads must be DER and lie inside the element that holds it: a refusal is a `ValueError`
    that names the rule the bytes break, never an `IndexError` or a key read from the wrong bytes."""
    with pytest.raises(ValueError, match=reason):
        certificate_fingerprint(certificate)
    with pytest.raises(ValueError, match=reason):
        certificate_validity(certificate)


def test_a_validity_that_holds_no_time_is_refused() -> None:
    certificate = _edited(_element(0x17, b"240101000000Z"), _element(0x04, b"240101000000Z"))
    with pytest.raises(ValueError, match=_NOT_A_TIME):
        certificate_validity(certificate)


@pytest.mark.parametrize(
    ("inside", "what"),
    [
        pytest.param(_VALIDITY, "validity", id="its-validity"),
        pytest.param(_KEY, "subjectPublicKeyInfo", id="its-key"),
    ],
)
def test_a_child_past_its_parent_is_refused_even_when_the_bytes_hold_it(inside: bytes, what: str) -> None:
    """The tbsCertificate says it ends four bytes before the end of its validity or of its key, which the bytes after
    it hold, its length in DER's shortest form: the walk reads no field past its end."""
    content = _tbs_content()
    short = b"\x30" + _length(content.index(inside) + len(inside) - 4) + content
    certificate = _element(0x30, short + _element(0x30, b"") + _element(0x03, b"\x00"))
    with pytest.raises(ValueError, match=f"{what} {_PAST_ITS_PARENT}"):
        certificate_fingerprint(certificate)
    with pytest.raises(ValueError, match=f"{what} {_PAST_ITS_PARENT}"):
        certificate_validity(certificate)


def test_a_certificate_must_match_its_fingerprint_and_be_valid_now() -> None:
    options = TlsOptions(fingerprint=hashlib.sha256(_KEY).hexdigest())
    verify_peer(_GOOD, options, now=dt.datetime(2026, 1, 1, tzinfo=dt.UTC))
    with pytest.raises(ConnectionFailedError, match="valid from"):
        verify_peer(_GOOD, options, now=dt.datetime(2031, 1, 1, tzinfo=dt.UTC))
    with pytest.raises(ConnectionFailedError, match="does not match"):
        verify_peer(_GOOD, TlsOptions(fingerprint="00" * 32))
    with pytest.raises(ConnectionFailedError, match="no certificate"):
        verify_peer(None, options)
    with pytest.raises(ConnectionFailedError, match="cannot be read"):
        verify_peer(_GOOD[:-1], options)


def test_the_hash_of_the_whole_certificate_is_no_fingerprint() -> None:
    whole = TlsOptions(fingerprint=hashlib.sha256(_GOOD).hexdigest())
    with pytest.raises(ConnectionFailedError, match="does not match"):
        verify_peer(_GOOD, whole, now=dt.datetime(2026, 1, 1, tzinfo=dt.UTC))


# Statements


def test_text_and_a_mapping_are_sent_as_written() -> None:
    assert compile_statement("FROM [A].[B] WHERE [X] = @x", {"x": 1}) == ("FROM [A].[B] WHERE [X] = @x", {"x": 1})
    assert compile_statement("LIST DATABASE", None) == ("LIST DATABASE", None)


@pytest.mark.parametrize("statement", [b"LIST DATABASE", 1, None])
def test_statement_of_another_type_is_refused(statement: object) -> None:
    with pytest.raises(TypeError, match="statement"):
        compile_statement(statement, None)


def test_parameters_must_be_a_mapping() -> None:
    with pytest.raises(TypeError, match="mapping"):
        compile_statement("FROM [A].[B]", [1, 2])  # type: ignore[arg-type]


@pytest.mark.skipif(sys.version_info >= (3, 14), reason="t-strings exist from Python 3.14")
def test_older_python_takes_text_only() -> None:
    with pytest.raises(TypeError):
        compile_statement(("FROM", 1), None)
