# SPDX-License-Identifier: Apache-2.0
"""The `mnemic-codegen` command: read a database's catalog over MQL and write, or check, its typed module."""

from __future__ import annotations

import argparse
import os
import pathlib
import ssl
import sys
from collections.abc import Mapping, Sequence
from typing import Final, TextIO

from mnemic._certificate import read_fingerprint
from mnemic._lexer import NameRefusedError, write_name
from mnemic._sync import connect
from mnemic._tls import TlsOptions
from mnemic._url import Address, UrlError, parse_url, with_database
from mnemic.codegen._catalog import CodegenError, read_catalog
from mnemic.codegen._names import parse_name
from mnemic.codegen._render import generate
from mnemic.errors import MnemicError
from mnemic.protocol.schema import is_blank

__all__ = ["is_current", "main"]

_PLACEHOLDER: Final = "{database}"


def is_current(path: pathlib.Path, text: str) -> bool:
    """Whether the file at `path` holds exactly `text`, as UTF-8 with `\\n` line ends."""
    try:
        return path.read_bytes() == text.encode("utf-8")
    except FileNotFoundError:
        return False


def _report(line: str, stream: TextIO | None) -> None:
    """Write `line` of the command's report to `stream` by the stream's own error handler, and where that handler fails,
    with each character its encoding cannot hold escaped, as `\\u5e97`: a report never fails the command, which has
    written the modules it reports, nor hides what failed it. A stream that is `None`, as under `pythonw`, gets nothing,
    as from `print`."""
    if stream is None:
        return
    try:
        stream.write(line + "\n")
    except UnicodeEncodeError:
        # A text stream encodes the whole line before it writes any of it, so nothing of the line was written.
        encoding = getattr(stream, "encoding", None) or "ascii"
        stream.write((line + "\n").encode(encoding, "backslashreplace").decode(encoding))


def _given(value: str | None, option: str, variable: str, environment: Mapping[str, str]) -> tuple[str | None, str]:
    """An option's value and where it came from: the option's as given when it is on the command line, and only when
    the option is absent the environment variable's as it is set, so an empty or malformed value of either is refused
    and never falls back to the variable or to no value; the value is `None` only when the variable is unset too."""
    if value is not None:
        return value, option
    return environment.get(variable), variable


def _parser() -> argparse.ArgumentParser:
    # An option is spelled out in full, as in every Mnemic generator: argparse would otherwise read an unknown option
    # that begins a known one, such as `--ur` or `--che`, as that one, where the conventions page calls it unknown.
    # `--help` is an option of the command's own rather than argparse's, which prints the help as it meets the option
    # and exits with 0, before it reports an unknown option given beside it or reads the values given with it: an
    # option the command refuses wins over `--help`, as in every Mnemic generator, and `--out`, which the command
    # requires, is checked only without it.
    parser = argparse.ArgumentParser(
        prog="mnemic-codegen",
        description="Write typed Python models of a Mnemic database's collections, read from its catalog over MQL.",
        allow_abbrev=False,
        add_help=False,
    )
    parser.add_argument(
        "-h",
        "--help",
        action="store_true",
        help="print these options and exit, without connecting or writing anything",
    )
    parser.add_argument(
        "--url",
        help="the server and the database, such as tcps://user:password@host:5150/shop; MNEMIC_URL when absent",
    )
    parser.add_argument("--out", help="the module to write; with several --database, it holds {database}")
    parser.add_argument(
        "--namespace", action="append", default=[], help="the collections, enums and named types of a namespace"
    )
    parser.add_argument("--collection", action="append", default=[], help="one collection, such as [Shop].[Products]")
    parser.add_argument("--database", action="append", default=[], help="a database to generate instead of the URL's")
    parser.add_argument(
        "--fingerprint",
        help="the server certificate's fingerprint, for a tcps:// URL; MNEMIC_TLS_FINGERPRINT when absent",
    )
    parser.add_argument("--ca-file", help="certificate authorities to trust besides the platform's, in a PEM file")
    parser.add_argument(
        "--check",
        action="store_true",
        help="write nothing, and exit with 1 when the module is missing or differs from what the catalog generates",
    )
    return parser


def _tls(
    parser: argparse.ArgumentParser,
    args: argparse.Namespace,
    address: Address | None,
    url_source: str,
    environment: Mapping[str, str],
) -> TlsOptions | None:
    """The TLS options of a fingerprint or `--ca-file`: a certificate trusted by its fingerprint, or the platform's
    authorities and the file's; `None` when neither is given, the URL's own fingerprint then trusting the server alone.

    The fingerprint is `--fingerprint` as given, or `MNEMIC_TLS_FINGERPRINT` as it is set when the option is absent, so
    an empty one is no fingerprint wherever it comes from, and only an unset variable leaves none; it must name the same
    bytes as the URL's `?fingerprint=`, when the URL names one, in any spelling. A `--ca-file` given empty names no
    file. A `--ca-file` is whatever can be read by its name, a pipe such as `<(echo "$CA_PEM")` included, and read once,
    since a pipe gives its bytes to one reader; it is refused when it cannot be read or holds no certificate, a PEM file
    of certificate revocation lists alone included, which OpenSSL loads without a failure, and beside a fingerprint
    from the URL, `--fingerprint` or `MNEMIC_TLS_FINGERPRINT`. Each refusal names where its value came from. `address`
    is `None` when there is no URL to apply them to, as beside `--help` without `--url`.
    """
    fingerprint, fingerprint_source = _given(args.fingerprint, "--fingerprint", "MNEMIC_TLS_FINGERPRINT", environment)
    ca_file: str | None = args.ca_file
    digest = None
    if fingerprint is not None:
        if not fingerprint:
            parser.error(f"{fingerprint_source} is empty, which is no certificate fingerprint")
        digest = read_fingerprint(fingerprint)
        if digest is None:
            parser.error(
                f"{fingerprint_source} is not 64 hexadecimal digits with an optional ':' between two pairs, "
                "which a certificate fingerprint is"
            )
    if address is not None and address.fingerprint is not None:
        if digest is not None and digest != address.fingerprint:
            parser.error(f"{fingerprint_source} names other bytes than the URL's fingerprint; give one of them")
        if ca_file is not None:
            parser.error(
                f"{url_source}'s fingerprint trusts one key in place of every authority, so it takes no --ca-file"
            )
    if fingerprint is None and ca_file is None:
        return None
    if address is not None and not address.tls:
        source = fingerprint_source if fingerprint is not None else "--ca-file"
        parser.error(f"{source} applies to a tcps:// URL, since a tcp:// server presents no certificate")
    if fingerprint is not None and ca_file is not None:
        parser.error(f"{fingerprint_source} trusts one key in place of every authority, so it takes no --ca-file")
    if ca_file is not None:
        if not ca_file:
            parser.error("--ca-file names a file of certificate authorities, which an empty path does not")
        # The file alone first, so that its certificates are counted apart from the platform's, which are added after.
        try:
            context = ssl.create_default_context(ssl.Purpose.SERVER_AUTH, cafile=ca_file)
        except ssl.SSLError as error:
            parser.error(f"--ca-file {ca_file!r} holds no certificate: {error}")
        except (OSError, ValueError) as error:
            parser.error(f"--ca-file {ca_file!r} cannot be read: {error}")
        if context.cert_store_stats()["x509"] == 0:
            parser.error(f"--ca-file {ca_file!r} holds no certificate, only certificate revocation lists")
        context.load_default_certs(ssl.Purpose.SERVER_AUTH)
        context.minimum_version = ssl.TLSVersion.TLSv1_2
        return TlsOptions(context=context)
    return TlsOptions(fingerprint=fingerprint)


def _plan(
    parser: argparse.ArgumentParser, args: argparse.Namespace, environment: Mapping[str, str], *, requires: bool
) -> tuple[list[str], TlsOptions | None]:
    """The URLs to generate from and the TLS options to connect with, refusing through `parser` every option `main`
    lists as missing or malformed; without `requires`, as beside `--help`, an option the command requires that is
    absent is not refused, and neither is a check that needs it."""
    given_url, url_source = _given(args.url, "--url", "MNEMIC_URL", environment)
    if given_url is None and requires:
        parser.error("give the server and the database with --url or MNEMIC_URL")
    if given_url is not None and not given_url:
        parser.error(f"{url_source} is empty, which names no server")
    if args.out is None and requires:
        parser.error("the following arguments are required: --out")
    if args.out is not None and not args.out:
        parser.error("--out names the module to write, which an empty path does not")
    address = None
    if given_url is not None:
        try:
            address = parse_url(given_url)
        except UrlError as error:
            parser.error(f"{url_source}: {error}")
    for database in args.database:
        if is_blank(database):
            parser.error("--database names a database, which is not empty or only white space")
    for namespace in args.namespace:
        # A namespace is a name, refused by the rule each part of a `--collection` is read by.
        try:
            write_name(namespace)
        except NameRefusedError as error:
            parser.error(f"--namespace: {error}")
    for collection in args.collection:
        try:
            namespace, _ = parse_name(collection)
        except ValueError as error:
            parser.error(f"--collection: {error}")
        if not namespace:
            parser.error(
                f"--collection names a collection as [Namespace].[Name], as every collection is named: {collection}"
            )
    databases: list[str | None] = list(args.database) or [None]
    if address is not None and databases == [None] and is_blank(address.db_name):
        parser.error(f"{url_source} names no database: add one to its URL, or give --database")
    if args.out is not None and len(databases) > 1 and _PLACEHOLDER not in args.out:
        parser.error(f"with several --database, --out holds {_PLACEHOLDER}")
    urls: list[str] = []
    if given_url is not None:
        for database in databases:
            try:
                urls.append(given_url if database is None else with_database(given_url, database))
            except UrlError as error:
                parser.error(f"--database: {error}")
    tls = _tls(parser, args, address, url_source, environment)
    return urls, tls


def main(argv: Sequence[str] | None = None) -> int:
    """Run `mnemic-codegen` with `argv` (the process's arguments by default); the exit status it returns.

    0 when every module was written or is current; 1 when `--check` found one missing or stale, a server refused or
    could not be reached, its TLS handshake failing included, or a choice names nothing in the catalog; 2, through
    `SystemExit`, before anything connects, when an option is missing, unknown or malformed, as the conventions page's
    code generation lists them: an option abbreviated, which is an unknown one; an empty `--out`; a URL, from `--url`
    or `MNEMIC_URL`, that is empty or does not parse, or names no database without `--database`; a `--database` that is
    blank, by Unicode's White_Space set, or holds a lone surrogate, which no UTF-8 holds, refused by the URL grammar's
    `utf8` rule; a `--namespace` that MQL reads as no name, blank by the same set or holding a lone surrogate, refused
    by the name rule each part of a `--collection` is read by; a `--collection` not written `[Namespace].[Name]`; a
    fingerprint, from `--fingerprint` or `MNEMIC_TLS_FINGERPRINT`, that is empty, not written by the fingerprint grammar
    or naming other bytes than the URL's; a `--ca-file` that cannot be read or holds no certificate; a fingerprint or a
    `--ca-file` with a `tcp://` URL; and a fingerprint, from the URL, `--fingerprint` or `MNEMIC_TLS_FINGERPRINT`,
    together with a `--ca-file`. An option given is used as given and never falls back to its variable, and a variable
    is read only when its option is absent, as it is set, so only an unset one leaves the option without a value. What
    the command reports never changes its exit status: a character its stream cannot encode is written escaped.

    `--help`, or `-h`, prints the options and exits with 0 without connecting, unless an option given beside it is
    refused, which exits with 2 as it would without it; the options the command requires and the environment are not
    checked then.
    """
    parser = _parser()
    args = parser.parse_args(argv)
    if args.help:
        # The options given are checked, those required and the environment are not, so `--help` alone prints it.
        _plan(parser, args, {}, requires=False)
        parser.print_help(sys.stdout)
        return 0
    urls, tls = _plan(parser, args, os.environ, requires=True)
    stale = False
    for url in urls:
        try:
            out = pathlib.Path(args.out.replace(_PLACEHOLDER, parse_url(url).db_name))
            with connect(url, tls=tls) as connection:
                catalog = read_catalog(connection)
            text = generate(catalog, namespaces=args.namespace, collections=args.collection)
            if args.check:
                if not is_current(out, text):
                    _report(f"mnemic-codegen: {out} is stale; run mnemic-codegen without --check.", sys.stderr)
                    stale = True
            else:
                if not is_current(out, text):
                    out.parent.mkdir(parents=True, exist_ok=True)
                    out.write_text(text, encoding="utf-8", newline="\n")
                _report(f"Wrote {out}.", sys.stdout)
        except (MnemicError, CodegenError, OSError, ValueError) as error:
            _report(f"mnemic-codegen: {error}", sys.stderr)
            return 1
    return 1 if stale else 0
