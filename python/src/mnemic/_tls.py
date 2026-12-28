# SPDX-License-Identifier: Apache-2.0
"""TLS for `tcps://`: TLS 1.2 and 1.3 only, the system trust store by default, or a server trusted by its certificate
fingerprint, the SHA-256 of the certificate's public key."""

from __future__ import annotations

import dataclasses
import datetime as _dt
import hmac
import os
import ssl
from collections.abc import Sequence
from dataclasses import dataclass, field
from typing import Final

from mnemic._certificate import certificate_fingerprint, certificate_validity, fingerprint_text, parse_fingerprint
from mnemic._secret import Secret
from mnemic.errors import ConnectionFailedError

__all__ = ["DEFAULT_TLS_HANDSHAKE_TIMEOUT", "TlsOptions", "build_context", "toward", "trusted", "verify_peer"]

DEFAULT_TLS_HANDSHAKE_TIMEOUT: Final = 10.0
"""Seconds a TLS handshake may take before the connection fails."""


@dataclass(frozen=True, slots=True, init=False)
class TlsOptions:
    """How a `tcps://` connection trusts its server, and the certificate it presents for mutual TLS.

    With no options the server's certificate must chain to an authority the system trusts and name the URL's host.
    `fingerprint` trusts exactly the certificate whose fingerprint it is, the SHA-256 of the certificate's public key
    that the server logs, while it is valid, in place of the authority and the host name: the way to trust a server's
    own self-signed certificate, which keeps its fingerprint when the server renews it. It is 64 hexadecimal digits in
    either case, with an optional `:` between two pairs, as a URL's `?fingerprint=` is, which a connection's URL may
    give instead. `ca_file` trusts the authorities in a PEM file instead of the system's. `client_certificate` (a PEM
    certificate chain) and `client_key` are presented when the server asks for a client certificate. `context`
    replaces the whole configuration with an `ssl.SSLContext` of your own, which must still refuse anything below TLS
    1.2. `handshake_timeout` bounds the TLS handshake, which fails with `ConnectionFailedError` past it.
    `client_key_password` is kept so that no view or copy of the options shows it, and options that hold one are not
    pickled.
    """

    fingerprint: str | None = None
    ca_file: str | os.PathLike[str] | None = None
    client_certificate: str | os.PathLike[str] | None = None
    client_key: str | os.PathLike[str] | None = None
    client_key_password: Secret | None = field(default=None, repr=False)
    server_name: str | None = None
    """The name sent as SNI and checked against the certificate, when it is not the URL's host."""
    context: ssl.SSLContext | None = None
    handshake_timeout: float = DEFAULT_TLS_HANDSHAKE_TIMEOUT
    """Seconds the TLS handshake may take before the connection fails."""
    certificate_fingerprints: Sequence[str] = ()
    """The fingerprints of several servers that hold the same data, any of which is trusted; in place of
    `fingerprint`, which names one."""
    _digests: tuple[bytes, ...] = field(default=(), init=False, repr=False, compare=False)

    def __init__(
        self,
        fingerprint: str | None = None,
        ca_file: str | os.PathLike[str] | None = None,
        client_certificate: str | os.PathLike[str] | None = None,
        client_key: str | os.PathLike[str] | None = None,
        client_key_password: str | bytes | Secret | None = None,
        server_name: str | None = None,
        context: ssl.SSLContext | None = None,
        handshake_timeout: float = DEFAULT_TLS_HANDSHAKE_TIMEOUT,
        certificate_fingerprints: Sequence[str] = (),
    ) -> None:
        kept = None if client_key_password is None else Secret(client_key_password)
        # A refusal's traceback shows the variables of this frame.
        del client_key_password
        object.__setattr__(self, "fingerprint", fingerprint)
        object.__setattr__(self, "ca_file", ca_file)
        object.__setattr__(self, "client_certificate", client_certificate)
        object.__setattr__(self, "client_key", client_key)
        object.__setattr__(self, "client_key_password", kept)
        object.__setattr__(self, "server_name", server_name)
        object.__setattr__(self, "context", context)
        object.__setattr__(self, "handshake_timeout", handshake_timeout)
        if isinstance(certificate_fingerprints, (str, bytes)):
            raise TypeError("The certificate fingerprints are a sequence of texts, not one text.")
        object.__setattr__(self, "certificate_fingerprints", tuple(certificate_fingerprints))
        object.__setattr__(self, "_digests", ())
        self._check()

    def _check(self) -> None:
        if not self.handshake_timeout > 0:
            raise ValueError("A TLS handshake timeout is a positive number of seconds.")
        if self.fingerprint is not None and self.certificate_fingerprints:
            raise ValueError("Give either fingerprint, for one server, or certificate_fingerprints.")
        fingerprints = self.certificate_fingerprints if self.fingerprint is None else (self.fingerprint,)
        if fingerprints:
            if self.ca_file is not None or self.context is not None:
                raise ValueError(
                    "A fingerprint takes the place of the authorities, so it cannot be combined with ca_file or "
                    "context."
                )
            object.__setattr__(self, "_digests", tuple(parse_fingerprint(text) for text in fingerprints))
        if self.client_key is not None and self.client_certificate is None:
            raise ValueError("A client key needs its client_certificate.")
        if self.context is not None:
            if self.ca_file is not None or self.client_certificate is not None:
                raise ValueError("A context of your own carries its trust and certificates itself.")
            _check_versions(self.context)

    @property
    def digests(self) -> tuple[bytes, ...]:
        """The fingerprints a server is trusted by, each as its 32 bytes."""
        return self._digests


def trusted(options: TlsOptions | None, fingerprints: Sequence[bytes]) -> TlsOptions | None:
    """The TLS options a connection opens with, given its `options` and the `fingerprints` its URL names, by the
    conventions page's certificate fingerprints: fingerprints in either alone, or the same bytes in both, trust the
    server by them; fingerprints of different bytes, and a URL's fingerprint beside a `ca_file` or a `context`, the
    application's own trust, raise `ValueError` before any socket opens, since each would decide alone which
    certificate to trust."""
    if not fingerprints:
        return options
    if options is None:
        return _by_fingerprints(TlsOptions(), fingerprints)
    if options.digests:
        if set(options.digests) != set(fingerprints):
            raise ValueError("The URL's fingerprint and the TLS options' fingerprint are different; give one of them.")
        return options
    if options.ca_file is not None or options.context is not None:
        own = "ca_file" if options.ca_file is not None else "context"
        raise ValueError(f"The URL's fingerprint takes the place of the authorities, so the TLS options take no {own}.")
    return _by_fingerprints(options, fingerprints)


def _by_fingerprints(options: TlsOptions, fingerprints: Sequence[bytes]) -> TlsOptions:
    texts = [fingerprint_text(each) for each in fingerprints]
    if len(texts) == 1:
        return dataclasses.replace(options, fingerprint=texts[0], certificate_fingerprints=())
    return dataclasses.replace(options, fingerprint=None, certificate_fingerprints=texts)


def toward(options: TlsOptions, fingerprint: bytes | None) -> TlsOptions:
    """The TLS options of a connection to one server of a group, whose `fingerprint` in the group's list is trusted
    beside the application's own, when it trusts by any. A `server_name` holds for every server."""
    if fingerprint is None or not options.digests or fingerprint in options.digests:
        return options
    return _by_fingerprints(options, (*options.digests, fingerprint))


def _check_versions(context: ssl.SSLContext) -> None:
    minimum = context.minimum_version
    if minimum is ssl.TLSVersion.MINIMUM_SUPPORTED or minimum < ssl.TLSVersion.TLSv1_2:
        raise ValueError("A TLS context for Mnemic sets minimum_version to TLS 1.2 or 1.3.")
    if context.verify_mode is ssl.CERT_NONE:
        raise ValueError(
            "A TLS context for Mnemic verifies its server; trust a self-signed certificate by its fingerprint instead."
        )


def build_context(options: TlsOptions) -> ssl.SSLContext:
    """The client context the options describe."""
    if options.context is not None:
        return options.context
    if options.digests:
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        # The fingerprint stands in for the chain and the host name; `verify_peer` checks it before any frame is
        # written.
        context.check_hostname = False
        context.verify_mode = ssl.CERT_NONE
    else:
        context = ssl.create_default_context(ssl.Purpose.SERVER_AUTH, cafile=options.ca_file)
    context.minimum_version = ssl.TLSVersion.TLSv1_2
    context.maximum_version = ssl.TLSVersion.TLSv1_3
    if options.client_certificate is not None:
        password = options.client_key_password
        # Handed over as a function, so that no frame of a failure holds it.
        context.load_cert_chain(
            options.client_certificate, options.client_key, None if password is None else password.reveal
        )
    return context


def untrusted(message: str) -> ConnectionFailedError:
    """The failure of a connection whose server's certificate is not trusted."""
    error = ConnectionFailedError(message)
    error.untrusted_certificate = True
    return error


def verify_peer(certificate: bytes | None, options: TlsOptions, now: _dt.datetime | None = None) -> None:
    """Check a server trusted by its fingerprint: the SHA-256 of the `subjectPublicKeyInfo` its DER certificate holds,
    compared as 32 bytes, and that the certificate is inside its validity period."""
    if not options.digests:
        return
    if certificate is None:
        raise untrusted("The server presented no certificate to compare with the fingerprint.")
    try:
        fingerprint = certificate_fingerprint(certificate)
        not_before, not_after = certificate_validity(certificate)
    except ValueError as error:
        raise untrusted(f"The server's certificate cannot be read: {error}") from error
    # Each is compared, so that the time taken does not say which one matched.
    same = [hmac.compare_digest(fingerprint, digest) for digest in options.digests]
    if not any(same):
        raise untrusted("The server's certificate does not match the fingerprint it is trusted by.")
    moment = now or _dt.datetime.now(_dt.UTC)
    if not not_before <= moment < not_after:
        raise untrusted(f"The certificate is valid from {not_before.isoformat()} to {not_after.isoformat()}, not now.")
