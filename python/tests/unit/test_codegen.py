# SPDX-License-Identifier: Apache-2.0
"""The code generator offline: its names, its determinism, the golden file it writes from the recorded catalog, that
module decoding the kit's rows and refusing rows of another shape, and a module of hostile names that still imports
and type-checks."""

from __future__ import annotations

import contextlib
import copy
import dataclasses
import importlib
import importlib.metadata
import importlib.util
import io
import os
import pathlib
import random
import ssl
import sys
from typing import Any, Final, NoReturn

import pytest
from mypy import api as mypy_api

import mnemic.models as _models
from mnemic import codegen
from mnemic._tls import TlsOptions
from mnemic._url import parse_url
from mnemic.codegen import _cli, _names
from mnemic.errors import ConnectionFailedError
from mnemic.protocol.rows import Row, RowDecoder
from mnemic.protocol.schema import decode_result_schema
from support.codegen import DATA, GOLDEN_MODULE, fixture
from support.kit import load

_AUTHORITY: Final = DATA / "codegen_authority.pem"
"""A self-signed certificate authority, which a `--ca-file` adds to the platform's."""
_AUTHORITY_SUBJECT: Final = ((("commonName", "mnemic-codegen test authority"),),)
_CRL: Final = (DATA / "codegen_crl.pem").read_text(encoding="utf-8")
"""A certificate revocation list that `_AUTHORITY` signed and no certificate, which OpenSSL loads without a failure."""


@pytest.mark.parametrize(
    ("name", "expected"),
    [
        ("[Kit].[Orders]", "KitOrders"),
        ("[Big]", "Big"),
        ("[Odd Names].[Line items]", "OddNamesLineItems"),
        ("[2024].[Sales]", "_2024Sales"),
        ("[Kit].[2nd]", "Kit2nd"),
        ("[!]", "Unnamed"),
        ("[None]", "None_"),
        ("[true]", "True_"),
        pytest.param("[a\u2e2fb]", "AB", id="a letter no identifier holds"),
        pytest.param("[\u0f33]", "Unnamed", id="a number no identifier holds"),
        pytest.param("[\u0390]", "\u03aa\u0301", id="an upper case Python normalizes"),
        pytest.param("[\u0939\u093f\u0902\u0926\u0940]", "\u0939\u093f\u0902\u0926\u0940", id="combining marks"),
    ],
)
def test_class_names_join_namespace_and_name_in_pascal_case(name: str, expected: str) -> None:
    assert _names.class_name(name) == expected


@pytest.mark.parametrize(
    ("name", "expected"),
    [
        ("Id", "id"),
        ("CustomerId", "customer_id"),
        ("PostalCode", "postal_code"),
        ("I16", "i16"),
        ("Last4", "last4"),
        ("HTTPServer", "http_server"),
        ("_type", "type"),
        ("unit price", "unit_price"),
        ("2nd", "field_2nd"),
        ("class", "class_"),
        ("from_row", "from_row_"),
        ("Int", "int_"),
        ("Größe", "größe"),
        ("!", "field"),
        pytest.param("a\u2e2fb", "a_b", id="a letter no identifier holds"),
        pytest.param("\u09f4", "field", id="a number no identifier holds"),
        pytest.param("\u0939\u093f\u0902\u0926\u0940", "\u0939\u093f\u0902\u0926\u0940", id="combining marks"),
    ],
)
def test_attribute_names_are_snake_case_identifiers(name: str, expected: str) -> None:
    assert _names.attribute_name(name) == expected


@pytest.mark.parametrize(
    ("label", "expected"),
    [
        ("Pending", "PENDING"),
        ("It's refunded", "ITS_REFUNDED"),
        ("inProgress", "IN_PROGRESS"),
        ("2xl", "V_2XL"),
        ("_", "MEMBER"),
        pytest.param("\u0390", "\u03aa\u0301", id="an upper case Python normalizes"),
        pytest.param("\u0f33", "MEMBER", id="a number no identifier holds"),
    ],
)
def test_enum_members_are_upper_snake_case(label: str, expected: str) -> None:
    assert _names.member_name(label) == expected


def test_taken_names_get_the_lowest_free_number() -> None:
    table = _names.IdentifierTable(("Reserved",), separator="")
    assert [table.take("Name"), table.take("Name"), table.take("Reserved"), table.take("Name")] == [
        "Name",
        "Name2",
        "Reserved2",
        "Name3",
    ]
    snake = _names.IdentifierTable((), separator="_")
    assert [snake.take("id"), snake.take("id")] == ["id", "id_2"]


@pytest.mark.parametrize(
    ("text", "expected"),
    [
        ("plain", '"plain"'),
        ('a "quote" and a \\', '"a \\"quote\\" and a \\\\"'),
        ("Malmö", '"Malmö"'),
        ("line\nbreak" + chr(0x2028), '"line\\nbreak\\u2028"'),
        pytest.param(
            "a" + chr(0x202E) + "b" + chr(0x2066) + "c" + chr(0x200F) + "d" + chr(0x061C),
            '"a\\u202eb\\u2066c\\u200fd\\u061c"',
            id="characters that turn the text's direction",
        ),
    ],
)
def test_string_literals_escape_what_python_text_cannot_hold(text: str, expected: str) -> None:
    assert _names.literal(text) == expected
    assert eval(expected) == text


def test_the_recorded_catalog_generates_the_golden_file() -> None:
    assert codegen.generate(fixture()) == GOLDEN_MODULE.read_text(encoding="utf-8")


def test_output_does_not_depend_on_the_order_the_catalog_lists_things_in() -> None:
    shuffled = copy.deepcopy(fixture())
    shuffler = random.Random(7)
    for key in ("collections", "enums", "types"):
        shuffler.shuffle(shuffled[key])
    assert codegen.generate(shuffled) == codegen.generate(fixture())


def test_the_header_names_the_server_the_database_and_the_schema_level() -> None:
    header = codegen.generate(fixture()).splitlines()[:2]
    assert header == [
        f"# Generated by mnemic-codegen from Mnemic 1.0.0: database 'golden', schema level {fixture()['schemaLevel']}.",
        "# Do not edit: run mnemic-codegen again after a migration, and mnemic-codegen --check to find this file "
        "stale.",
    ]


def _names_defined(text: str) -> set[str]:
    return {line.split("(")[0].split(":")[0][6:] for line in text.splitlines() if line.startswith("class ")}


def test_a_collection_brings_the_enums_and_named_types_it_uses() -> None:
    text = codegen.generate(fixture(), collections=("[billing].[payments]",))
    assert _names_defined(text) == {
        "BillingKind",
        "BillingMoney",
        "BillingPayments",
        "BillingPaymentsCard",
        "BillingPaymentsFields",
        "BillingPaymentsInvoice",
    }


def test_a_namespace_brings_its_collections_enums_and_named_types() -> None:
    text = codegen.generate(fixture(), namespaces=("Kit",))
    assert "class KitOrders(" in text
    assert "class Billing" not in text
    assert "[Mnemic].[Migrations]" not in codegen.generate(fixture())


def test_an_unknown_collection_or_namespace_is_refused() -> None:
    with pytest.raises(codegen.CodegenError, match=r"\[Kit\]\.\[Nope\]"):
        codegen.generate(fixture(), collections=("[Kit].[Nope]",))
    with pytest.raises(codegen.CodegenError, match="Nope"):
        codegen.generate(fixture(), namespaces=("Nope",))


def test_the_console_script_runs_the_generator() -> None:
    (script,) = importlib.metadata.entry_points(group="console_scripts", name="mnemic-codegen")
    assert script.value == "mnemic.codegen:main"


@pytest.fixture(autouse=True)
def _unset_variables(monkeypatch: pytest.MonkeyPatch) -> None:
    """Every test starts with `MNEMIC_URL` and `MNEMIC_TLS_FINGERPRINT` unset, whatever the shell running it sets."""
    monkeypatch.delenv("MNEMIC_URL", raising=False)
    monkeypatch.delenv("MNEMIC_TLS_FINGERPRINT", raising=False)


def _no_connection(url: str, **_: object) -> NoReturn:
    pytest.fail(f"The command connected to {url} with an option it should have refused.")


@pytest.mark.parametrize(
    "arguments",
    [
        pytest.param(["--out", "m.py"], id="no-url"),
        pytest.param(["--url", "tcp://sa:pw@127.0.0.1:1/db"], id="no-out"),
        pytest.param(["--url", "tcp://sa:pw@127.0.0.1:1/db", "--out", "m.py", "--unknown"], id="unknown-option"),
        pytest.param(["--ur", "tcp://sa:pw@127.0.0.1:1/db", "--out", "m.py"], id="abbreviated-url"),
        pytest.param(["--url", "tcp://sa:pw@127.0.0.1:1/db", "--o", "m.py"], id="abbreviated-out"),
        pytest.param(["--url", "tcp://sa:pw@127.0.0.1:1/db", "--out", "m.py", "--che"], id="abbreviated-check"),
        pytest.param(["--url=tcp://sa:pw@127.0.0.1:1/db", "--out", "m.py", "--namesp=Kit"], id="abbreviated-equals"),
        pytest.param(["--url", "tcp://sa:pw@127.0.0.1:1/db", "--out="], id="empty-out"),
        pytest.param(["--url", "tcp://sa:pw@127.0.0.1:1/db", "--out", ""], id="empty-out-argument"),
        pytest.param(["--url", "http://h/db", "--out", "m.py"], id="url-scheme"),
        pytest.param(["--url", "tcp://sa:pw@h:1/a/b", "--out", "m.py"], id="url-path"),
        pytest.param(["--url", "tcp://sa:pw@[::1%eth0]:1/db", "--out", "m.py"], id="url-zone"),
        pytest.param(["--url", "tcp://sa:pw@h:1/db", "--out", "m.py", "--fingerprint", "00"], id="fingerprint"),
        pytest.param(["--url", "tcp://sa:pw@h:1/db", "--out", "m.py", "--collection", "Kit.Orders"], id="collection"),
        pytest.param(
            ["--url", "tcp://sa:pw@h:1/db", "--out", "m.py", "--collection", "[Orders]"], id="collection-unnamespaced"
        ),
        pytest.param(
            ["--url", "tcp://sa:pw@h:1/db", "--out", "m.py", "--collection", "[Kit].Orders"], id="collection-bare-name"
        ),
        pytest.param(
            ["--url", "tcp://sa:pw@h:1/db", "--out", "m.py", "--collection", "[Kit].[Orders] "], id="collection-after"
        ),
        pytest.param(
            ["--url", "tcp://sa:pw@h:1/db", "--out", "m.py", "--collection", "[\u00a0].[Orders]"], id="collection-blank"
        ),
        pytest.param(["--url", "tcp://sa:pw@h:1/db", "--out", "m.py", "--namespace", ""], id="namespace"),
        pytest.param(
            ["--url", "tcp://sa:pw@h:1/db", "--out", "m.py", "--namespace", "\u3000"], id="namespace-ideographic-space"
        ),
        pytest.param(["--url", "tcp://sa:pw@h:1/db", "--out", "m.py", "--database", " "], id="database"),
        pytest.param(["--url", "tcp://sa:pw@h:1/db", "--out", "m.py", "--database", "d\udcff"], id="database-no-text"),
        pytest.param(["--url", "tcp://sa:pw@h:1/db", "--out", "m.py", "--namespace", "\udcff"], id="namespace-no-text"),
        pytest.param(["--url", "tcp://sa:pw@h:1/db", "--out", "m.py", "--namespace", "K\x00it"], id="namespace-nul"),
        pytest.param(["--url", "tcp://sa:pw@h\udcff:1/db", "--out", "m.py"], id="url-host-no-text"),
        pytest.param(
            ["--url", "tcp://sa:pw@h:1/db", "--out", "m.py", "--database", "\u00a0\u2028"], id="database-no-break-space"
        ),
        pytest.param(["--url", "tcp://sa:pw@h:1/%C2%A0", "--out", "m.py"], id="url-database-no-break-space"),
        pytest.param(["--url", "tcp://sa:pw@h:1/%E2%80%87%0B", "--out", "m.py"], id="url-database-figure-space"),
        pytest.param(
            ["--url", "tcp://sa:pw@h:1/db", "--out", "m.py", "--database", "a", "--database", "b"], id="several"
        ),
        pytest.param(["--url", "tcp://sa:pw@h:1/", "--out", "m.py"], id="server-level-url"),
        pytest.param(["--url", "tcps://sa:pw@h:1/db", "--out", "m.py", "--ca-file", "missing.pem"], id="ca-file"),
        pytest.param(["--url", "tcps://sa:pw@h:1/db", "--out", "m.py", "--ca-file", "."], id="ca-file-directory"),
        pytest.param(["--url", "tcps://sa:pw@h:1/db", "--out", "m.py", "--fingerprint="], id="empty-fingerprint"),
        pytest.param(
            ["--url", "tcp://sa:pw@h:1/db", "--out", "m.py", "--fingerprint="], id="empty-fingerprint-without-tls"
        ),
        pytest.param(["--url", "tcps://sa:pw@h:1/db", "--out", "m.py", "--ca-file="], id="empty-ca-file-path"),
        pytest.param(["--url", "tcp://sa:pw@h:1/db", "--out", "m.py", "--ca-file="], id="empty-ca-file-without-tls"),
        pytest.param(
            ["--url", "tcps://sa:pw@h:1/db", "--out", "m.py", "--fingerprint=", "--ca-file="],
            id="empty-fingerprint-and-ca-file",
        ),
        pytest.param(
            ["--url", "tcps://sa:pw@h:1/db", "--out", "m.py", "--fingerprint", "00" * 32, "--ca-file", "x"], id="both"
        ),
        pytest.param(
            ["--url", "tcps://sa:pw@h:1/db?fingerprint=" + "00" * 32, "--out", "m.py", "--ca-file", "x"],
            id="url-fingerprint-and-ca-file",
        ),
        pytest.param(
            ["--url", "tcps://sa:pw@h:1/db?fingerprint=" + "00" * 32, "--out", "m.py", "--fingerprint", "11" * 32],
            id="url-fingerprint-and-another",
        ),
        pytest.param(["--url", "tcps://sa:pw@h:1/db?fingerprint=00", "--out", "m.py"], id="url-fingerprint-malformed"),
        pytest.param(
            ["--url", "tcp://sa:pw@h:1/db?fingerprint=" + "00" * 32, "--out", "m.py"], id="url-fingerprint-tcp"
        ),
        pytest.param(
            ["--url", "tcp://sa:pw@h:1/db", "--out", "m.py", "--fingerprint", "00" * 32], id="fingerprint-without-tls"
        ),
    ],
)
def test_a_missing_unknown_or_malformed_option_exits_with_2(
    arguments: list[str], monkeypatch: pytest.MonkeyPatch, tmp_path: pathlib.Path, capsys: pytest.CaptureFixture[str]
) -> None:
    """Each case exits with 2 before connecting, text that is not Unicode included, such as the lone surrogate an
    undecodable byte of a POSIX argument reads as."""
    monkeypatch.setattr(_cli, "connect", _no_connection)
    monkeypatch.chdir(tmp_path)
    with pytest.raises(SystemExit) as exited:
        codegen.main(arguments)
    assert exited.value.code == 2
    assert capsys.readouterr().err
    assert list(tmp_path.iterdir()) == []


@pytest.mark.parametrize(
    ("url", "fingerprint", "ca_file", "message"),
    [
        pytest.param("tcp://sa:pw@h:1/db", None, "", "tcps://", id="ca-file-without-tls"),
        pytest.param("tcp://sa:pw@h:1/db", "00" * 32, "", "tcps://", id="both-without-tls"),
        pytest.param("tcps://sa:pw@h:1/db", None, "", "no certificate", id="empty-ca-file"),
        pytest.param("tcps://sa:pw@h:1/db", None, "not a certificate\n", "no certificate", id="no-pem"),
        pytest.param("tcps://sa:pw@h:1/db", None, _CRL, "no certificate", id="a-revocation-list-alone"),
    ],
)
def test_a_ca_file_the_url_cannot_use_exits_with_2_before_connecting(
    url: str,
    fingerprint: str | None,
    ca_file: str | None,
    message: str,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: pathlib.Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """A `--ca-file` with a `tcp://` URL, which presents no certificate, alone or beside a fingerprint from
    `MNEMIC_TLS_FINGERPRINT`, and a CA file holding no certificate, empty, no PEM or only a certificate revocation list,
    which OpenSSL loads without a failure, are each malformed."""
    monkeypatch.setattr(_cli, "connect", _no_connection)
    if fingerprint is not None:
        monkeypatch.setenv("MNEMIC_TLS_FINGERPRINT", fingerprint)
    arguments = ["--url", url, "--out", str(tmp_path / "m.py")]
    if ca_file is not None:
        authority = tmp_path / "authority.pem"
        authority.write_text(ca_file, encoding="utf-8")
        arguments += ["--ca-file", str(authority)]
    with pytest.raises(SystemExit) as exited:
        codegen.main(arguments)
    assert exited.value.code == 2
    assert message in capsys.readouterr().err
    assert not (tmp_path / "m.py").exists()


def _connect_with_ca_file(monkeypatch: pytest.MonkeyPatch, ca_file: str, tmp_path: pathlib.Path) -> ssl.SSLContext:
    """The context the command connects with for `ca_file`, to a server this test has none of."""
    contexts: list[ssl.SSLContext] = []

    def connect(url: str, *, tls: TlsOptions | None = None, **_: object) -> NoReturn:
        assert tls is not None
        assert tls.context is not None
        contexts.append(tls.context)
        raise ConnectionFailedError("No server in this test.")

    monkeypatch.setattr(_cli, "connect", connect)
    assert codegen.main(["--url", _SECURE, "--out", str(tmp_path / "m.py"), "--ca-file", ca_file]) == 1
    (context,) = contexts
    return context


def _trusts_the_platform_and_the_authority(context: ssl.SSLContext) -> None:
    """`context` verifies as the platform's default context does, with its authorities and `_AUTHORITY` besides."""
    platform = ssl.create_default_context()
    assert context.cert_store_stats()["x509"] == platform.cert_store_stats()["x509"] + 1
    assert any(authority["subject"] == _AUTHORITY_SUBJECT for authority in context.get_ca_certs())
    assert (context.verify_mode, context.check_hostname, context.verify_flags, context.minimum_version) == (
        ssl.CERT_REQUIRED,
        True,
        platform.verify_flags,
        ssl.TLSVersion.TLSv1_2,
    )


def test_a_ca_file_adds_its_authorities_to_the_platforms(
    monkeypatch: pytest.MonkeyPatch, tmp_path: pathlib.Path
) -> None:
    """A `--ca-file` holding a certificate connects trusting the platform's authorities and the file's, verified as
    the platform's default context verifies, TLS 1.2 the least."""
    _trusts_the_platform_and_the_authority(_connect_with_ca_file(monkeypatch, str(_AUTHORITY), tmp_path))


@pytest.mark.skipif(sys.platform == "win32", reason="a pipe has a file name only where /dev/fd names descriptors")
def test_a_ca_file_that_is_a_pipe_is_read_as_a_file(monkeypatch: pytest.MonkeyPatch, tmp_path: pathlib.Path) -> None:
    """A `--ca-file` that can be read but is no regular file, such as the pipe `--ca-file <(echo "$CA_PEM")` names, is
    read as every other file is, and only once, since a pipe holds its bytes for one reader."""
    read_end, write_end = os.pipe()
    try:
        os.write(write_end, _AUTHORITY.read_bytes())
        os.close(write_end)
        write_end = -1
        _trusts_the_platform_and_the_authority(_connect_with_ca_file(monkeypatch, f"/dev/fd/{read_end}", tmp_path))
    finally:
        os.close(read_end)
        if write_end >= 0:
            os.close(write_end)


def test_a_server_that_cannot_be_reached_exits_with_1(tmp_path: pathlib.Path) -> None:
    out = tmp_path / "{database}.py"
    assert codegen.main(["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", str(out)]) == 1


_PLAIN: Final = "tcp://sa:pw@127.0.0.1:1/shop"
_SECURE: Final = "tcps://sa:pw@127.0.0.1:1/shop"
_FINGERPRINT: Final = "00" * 32
_OTHER: Final = "11" * 32
_SECURE_FINGERPRINTED: Final = f"{_SECURE}?fingerprint={_FINGERPRINT}"
_COUNTERPART: Final = {
    "--url": "MNEMIC_URL",
    "MNEMIC_URL": "--url",
    "--fingerprint": "MNEMIC_TLS_FINGERPRINT",
    "MNEMIC_TLS_FINGERPRINT": "--fingerprint",
}
"""The other source of each value, which an error about one source never names."""


@pytest.mark.parametrize(
    ("arguments", "environment", "source", "reason"),
    [
        pytest.param(["--url", ""], {"MNEMIC_URL": _PLAIN}, "--url", "empty", id="empty-url-never-falls-back"),
        pytest.param(["--url=http://h/shop"], {"MNEMIC_URL": _PLAIN}, "--url", "scheme", id="url-never-falls-back"),
        pytest.param(
            ["--url", _SECURE, "--fingerprint", ""],
            {"MNEMIC_TLS_FINGERPRINT": _FINGERPRINT},
            "--fingerprint",
            "empty",
            id="empty-fingerprint-never-falls-back",
        ),
        pytest.param(
            ["--url", _SECURE, "--fingerprint", "00"],
            {"MNEMIC_TLS_FINGERPRINT": _FINGERPRINT},
            "--fingerprint",
            "64 hexadecimal digits",
            id="fingerprint-never-falls-back",
        ),
        pytest.param(
            ["--url", _PLAIN, "--fingerprint", ""],
            {},
            "--fingerprint",
            "empty",
            id="empty-fingerprint-is-no-tcp-without-tls",
        ),
        pytest.param(
            ["--url", _PLAIN, "--fingerprint", _FINGERPRINT],
            {},
            "--fingerprint",
            "tcps://",
            id="fingerprint-without-tls",
        ),
        pytest.param(
            ["--url", _SECURE, "--fingerprint", _FINGERPRINT, "--ca-file", "authority.pem"],
            {},
            "--fingerprint",
            "--ca-file",
            id="fingerprint-and-ca",
        ),
        pytest.param([], {"MNEMIC_URL": ""}, "MNEMIC_URL", "empty", id="empty-url-variable"),
        pytest.param([], {"MNEMIC_URL": " "}, "MNEMIC_URL", "scheme", id="blank-url-variable"),
        pytest.param([], {"MNEMIC_URL": "http://h/shop"}, "MNEMIC_URL", "scheme", id="url-variable"),
        pytest.param([], {"MNEMIC_URL": "tcp://sa:pw@h:1/"}, "MNEMIC_URL", "no database", id="server-level-variable"),
        pytest.param([], {"MNEMIC_URL": "tcp://sa:pw@h\udcff:1/db"}, "MNEMIC_URL", "UTF-8", id="url-variable-no-text"),
        pytest.param(
            ["--url", _SECURE],
            {"MNEMIC_TLS_FINGERPRINT": ""},
            "MNEMIC_TLS_FINGERPRINT",
            "empty",
            id="empty-fingerprint-variable",
        ),
        pytest.param(
            ["--url", _PLAIN],
            {"MNEMIC_TLS_FINGERPRINT": ""},
            "MNEMIC_TLS_FINGERPRINT",
            "empty",
            id="empty-fingerprint-variable-without-tls",
        ),
        pytest.param(
            ["--url", _SECURE],
            {"MNEMIC_TLS_FINGERPRINT": " "},
            "MNEMIC_TLS_FINGERPRINT",
            "64 hexadecimal digits",
            id="blank-fingerprint-variable",
        ),
        pytest.param(
            ["--url", _SECURE],
            {"MNEMIC_TLS_FINGERPRINT": "00"},
            "MNEMIC_TLS_FINGERPRINT",
            "64 hexadecimal digits",
            id="fingerprint-variable",
        ),
        pytest.param(
            ["--url", _PLAIN],
            {"MNEMIC_TLS_FINGERPRINT": _FINGERPRINT},
            "MNEMIC_TLS_FINGERPRINT",
            "tcps://",
            id="fingerprint-variable-without-tls",
        ),
        pytest.param(
            ["--url", _SECURE, "--ca-file", "authority.pem"],
            {"MNEMIC_TLS_FINGERPRINT": _FINGERPRINT},
            "MNEMIC_TLS_FINGERPRINT",
            "--ca-file",
            id="fingerprint-variable-and-ca",
        ),
        pytest.param(
            ["--url", _SECURE_FINGERPRINTED, "--fingerprint", _OTHER],
            {},
            "--fingerprint",
            "the URL's fingerprint",
            id="fingerprint-and-another-in-the-url",
        ),
        pytest.param(
            ["--url", _SECURE_FINGERPRINTED],
            {"MNEMIC_TLS_FINGERPRINT": _OTHER},
            "MNEMIC_TLS_FINGERPRINT",
            "the URL's fingerprint",
            id="fingerprint-variable-and-another-in-the-url",
        ),
        pytest.param(
            [],
            {"MNEMIC_URL": _SECURE_FINGERPRINTED, "MNEMIC_TLS_FINGERPRINT": _OTHER},
            "MNEMIC_TLS_FINGERPRINT",
            "the URL's fingerprint",
            id="fingerprint-variable-and-another-in-the-url-variable",
        ),
        pytest.param(
            ["--url", _SECURE_FINGERPRINTED, "--ca-file", "authority.pem"],
            {},
            "--url",
            "--ca-file",
            id="url-fingerprint-and-ca",
        ),
    ],
)
def test_an_option_or_its_variable_is_used_as_given(
    arguments: list[str],
    environment: dict[str, str],
    source: str,
    reason: str,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: pathlib.Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """An option given on the command line is used as given, and its environment variable is read only when the option
    is absent and used as it is set: an empty or malformed value from either exits with 2 before connecting, naming
    where it came from, and never falls back to the variable or to no value."""
    for name, value in environment.items():
        monkeypatch.setenv(name, value)
    monkeypatch.setattr(_cli, "connect", _no_connection)
    monkeypatch.chdir(tmp_path)
    with pytest.raises(SystemExit) as exited:
        codegen.main([*arguments, "--out", "m.py"])
    assert exited.value.code == 2
    error = capsys.readouterr().err.splitlines()[-1]
    assert error.startswith("mnemic-codegen: error: ")
    assert (source in error, reason in error, _COUNTERPART[source] in error) == (True, True, False), error
    assert list(tmp_path.iterdir()) == []


@pytest.mark.parametrize(
    ("arguments", "environment", "url", "fingerprint"),
    [
        pytest.param([], {"MNEMIC_URL": _PLAIN}, _PLAIN, None, id="url-variable"),
        pytest.param(["--url", _PLAIN], {"MNEMIC_URL": ""}, _PLAIN, None, id="empty-url-variable-unread"),
        pytest.param(["--url", _PLAIN], {"MNEMIC_URL": "http://h/shop"}, _PLAIN, None, id="url-variable-unread"),
        pytest.param(
            ["--url", _SECURE],
            {"MNEMIC_TLS_FINGERPRINT": _FINGERPRINT},
            _SECURE,
            _FINGERPRINT,
            id="fingerprint-variable",
        ),
        pytest.param(
            ["--url", _SECURE, "--fingerprint", _FINGERPRINT],
            {"MNEMIC_TLS_FINGERPRINT": ""},
            _SECURE,
            _FINGERPRINT,
            id="empty-fingerprint-unread",
        ),
        pytest.param(
            ["--url", _SECURE, "--fingerprint", _FINGERPRINT],
            {"MNEMIC_TLS_FINGERPRINT": "00"},
            _SECURE,
            _FINGERPRINT,
            id="fingerprint-unread",
        ),
        pytest.param(["--url", _PLAIN], {}, _PLAIN, None, id="unset-fingerprint-variable"),
        pytest.param(["--url", _SECURE], {}, _SECURE, None, id="unset-fingerprint-variable-with-tls"),
        pytest.param(["--url", _SECURE_FINGERPRINTED], {}, _SECURE_FINGERPRINTED, None, id="url-fingerprint-alone"),
        pytest.param(
            ["--url", _SECURE_FINGERPRINTED, "--fingerprint", ":".join(["00"] * 32)],
            {},
            _SECURE_FINGERPRINTED,
            ":".join(["00"] * 32),
            id="url-fingerprint-and-the-same-one",
        ),
        pytest.param(
            [],
            {"MNEMIC_URL": _SECURE_FINGERPRINTED, "MNEMIC_TLS_FINGERPRINT": _FINGERPRINT.lower()},
            _SECURE_FINGERPRINTED,
            _FINGERPRINT.lower(),
            id="url-variable-fingerprint-and-the-same-variable",
        ),
    ],
)
def test_a_variable_is_read_only_when_its_option_is_absent(
    arguments: list[str],
    environment: dict[str, str],
    url: str,
    fingerprint: str | None,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: pathlib.Path,
) -> None:
    """A variable stands in for its absent option as it is set; given the option, the variable is never read, empty or
    malformed; and only an unset variable leaves the option without a value."""
    sent: list[tuple[str, str | None]] = []

    def connect(url: str, *, tls: TlsOptions | None = None, **_: object) -> NoReturn:
        sent.append((url, None if tls is None else tls.fingerprint))
        raise ConnectionFailedError("No server in this test.")

    for name, value in environment.items():
        monkeypatch.setenv(name, value)
    monkeypatch.setattr(_cli, "connect", connect)
    assert codegen.main([*arguments, "--out", str(tmp_path / "m.py")]) == 1
    assert sent == [(url, fingerprint)]


def test_every_database_keeps_the_urls_fingerprint() -> None:
    """Each `--database` replaces the URL's database by the URL grammar, and keeps the fingerprint its query names."""
    parser = _cli._parser()
    arguments = ["--url", _SECURE_FINGERPRINTED, "--out", "{database}.py", "--database", "a", "--database", "b"]
    urls, tls = _cli._plan(parser, parser.parse_args(arguments), {}, requires=True)
    assert urls == [f"tcps://sa:pw@127.0.0.1:1/{name}?fingerprint={_FINGERPRINT}" for name in ("a", "b")]
    assert tls is None


@pytest.mark.parametrize(
    "url",
    [
        pytest.param("tcp://sa:p[w\tx@127.0.0.1:1/", id="bracket-and-tab-in-the-password"),
        pytest.param("tcp://sa:p]w\r\n x@127.0.0.1:1/Other", id="bracket-and-line-ends-in-the-password"),
        *(pytest.param(entry["url"], id=f"kit-{entry['name']}") for entry in load("urls.json")["accepted"]),
    ],
)
def test_database_replaces_the_urls_own_by_the_url_grammar(
    url: str, monkeypatch: pytest.MonkeyPatch, tmp_path: pathlib.Path
) -> None:
    """`--database` replaces the URL's database and nothing else: the URL is read by the connection page's grammar,
    which leaves `[`, `]` and control characters in user information as they are."""
    sent: list[str] = []

    def connect(url: str, **_: object) -> NoReturn:
        sent.append(url)
        raise ConnectionFailedError("No server in this test.")

    monkeypatch.setattr(_cli, "connect", connect)
    database = " Shop\u00a0/%1"
    assert codegen.main(["--url", url, "--database", database, "--out", str(tmp_path / "m.py")]) == 1
    assert [parse_url(each) for each in sent] == [dataclasses.replace(parse_url(url), db_name=database)]


_GENERATED: Final = "generated\n"


def _generate_offline(monkeypatch: pytest.MonkeyPatch) -> None:
    """Every connection reads a catalog, which generates `_GENERATED`, from no server."""

    def connect(url: str, **_: object) -> contextlib.nullcontext[object]:
        return contextlib.nullcontext(object())

    def generate(catalog: object, **_: object) -> str:
        return _GENERATED

    monkeypatch.setattr(_cli, "connect", connect)
    monkeypatch.setattr(_cli, "read_catalog", lambda connection: {})
    monkeypatch.setattr(_cli, "generate", generate)


_LONE_SURROGATE_NAMES: Final = pytest.mark.skipif(
    sys.platform == "darwin", reason="APFS holds only file names that are UTF-8"
)


@pytest.mark.parametrize(
    ("arguments", "encoding", "errors", "written", "report"),
    [
        pytest.param(
            ["--out", "models_\u5e97.py"],
            "cp1252",
            "surrogateescape",
            ["models_\u5e97.py"],
            b"Wrote models_\\u5e97.py.\n",
            id="a-character-a-redirected-windows-stream-cannot-encode",
        ),
        pytest.param(
            ["--database", "\u5e97", "--database", "shop", "--out", "models_{database}.py"],
            "cp1252",
            "surrogateescape",
            ["models_\u5e97.py", "models_shop.py"],
            b"Wrote models_\\u5e97.py.\nWrote models_shop.py.\n",
            id="every-database-after-one-the-stream-cannot-encode",
        ),
        pytest.param(
            ["--out", "m\udcff.py"],
            "utf-8",
            "strict",
            ["m\udcff.py"],
            b"Wrote m\\udcff.py.\n",
            id="an-undecodable-byte-on-a-strict-stream",
            marks=_LONE_SURROGATE_NAMES,
        ),
        pytest.param(
            ["--out", "m\udcff.py"],
            "utf-8",
            "surrogateescape",
            ["m\udcff.py"],
            b"Wrote m\xff.py.\n",
            id="an-undecodable-byte-the-stream-writes-back",
            marks=_LONE_SURROGATE_NAMES,
        ),
    ],
)
def test_reporting_a_written_module_never_fails_the_command(
    arguments: list[str],
    encoding: str,
    errors: str,
    written: list[str],
    report: bytes,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: pathlib.Path,
) -> None:
    """The command exits with 0 once it wrote every module, whatever its standard output can encode: what the stream
    writes by its own error handler it writes so, and what the stream cannot encode, such as a character outside cp1252
    on a redirected Windows console or the lone surrogate of an undecodable byte on a strict UTF-8 stream, is written
    escaped, so the report never turns a written module into a failure or stops the databases after it."""
    _generate_offline(monkeypatch)
    written_bytes = io.BytesIO()
    stdout = io.TextIOWrapper(written_bytes, encoding=encoding, errors=errors, newline="\n")
    monkeypatch.setattr(sys, "stdout", stdout)
    monkeypatch.chdir(tmp_path)
    assert codegen.main(["--url", "tcp://sa:pw@127.0.0.1:1/shop", *arguments]) == 0
    assert sorted(path.name for path in tmp_path.iterdir()) == sorted(written)
    assert all((tmp_path / name).read_text(encoding="utf-8") == _GENERATED for name in written)
    stdout.flush()
    assert written_bytes.getvalue() == report


@pytest.mark.parametrize(
    ("arguments", "failure", "report"),
    [
        pytest.param(
            ["--out", "models_\u5e97.py", "--check"],
            None,
            b"mnemic-codegen: models_\\u5e97.py is stale; run mnemic-codegen without --check.\n",
            id="stale",
        ),
        pytest.param(
            ["--out", "m.py"],
            ConnectionFailedError("No server at \u5e97."),
            b"mnemic-codegen: No server at \\u5e97.\n",
            id="failed",
        ),
    ],
)
def test_reporting_a_failure_never_hides_it(
    arguments: list[str],
    failure: Exception | None,
    report: bytes,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: pathlib.Path,
) -> None:
    """A stale module or a failure exits with 1 and says what it was, also on a standard error stream that cannot
    encode a character of what it says, which it writes escaped."""
    _generate_offline(monkeypatch)
    if failure is not None:

        def connect(url: str, **_: object) -> NoReturn:
            raise failure

        monkeypatch.setattr(_cli, "connect", connect)
    written_bytes = io.BytesIO()
    stderr = io.TextIOWrapper(written_bytes, encoding="cp1252", errors="strict", newline="\n")
    monkeypatch.setattr(sys, "stderr", stderr)
    monkeypatch.chdir(tmp_path)
    assert codegen.main(["--url", "tcp://sa:pw@127.0.0.1:1/shop", *arguments]) == 1
    assert list(tmp_path.iterdir()) == []
    stderr.flush()
    assert written_bytes.getvalue() == report


def test_polymorphic_models_carry_an_envelope_that_is_never_null() -> None:
    text = codegen.generate(fixture())
    assert "    envelope: bytes\n" in text
    assert '_F("envelope", "Envelope", _V(_T.BYTES)),' in text
    assert "envelope: bytes | None" not in text


def test_every_subtype_field_keeps_its_declared_nullability() -> None:
    golden = _golden()
    collection_subtype = {spec.column: spec.value.nullable for spec in golden.KitFleetTruck.__mnemic__.extension}
    field_subtype = {spec.column: spec.value.nullable for spec in golden.KitGridsCellsWall.__mnemic__.extension}
    assert collection_subtype == {"Axles": False, "Payload": False, "Note": True}
    assert field_subtype == {"Height": False}


def test_check_reports_a_missing_or_different_file(tmp_path: pathlib.Path) -> None:
    out = tmp_path / "models.py"
    assert not codegen.is_current(out, "text\n")
    out.write_text("text\n", encoding="utf-8", newline="\n")
    assert codegen.is_current(out, "text\n")
    out.write_bytes(b"text\r\n")
    assert not codegen.is_current(out, "text\n")


# The golden module itself


def _golden() -> Any:
    return importlib.import_module("golden.catalog")


def _case_rows(name: str) -> list[Row]:
    case = next(case for case in load("results.json")["cases"] if case["name"] == name)
    decoder = RowDecoder(decode_result_schema(bytes.fromhex(case["schema"])))
    return [decoder.decode(bytes.fromhex(document)) for document in case["rows"]]


def test_golden_module_decodes_a_polymorphic_collections_rows() -> None:
    golden = _golden()
    car, bike = (golden.KIT_VEHICLES.decode(row) for row in _case_rows("a polymorphic collection's rows"))
    assert isinstance(car, golden.KitVehiclesCar)
    assert (car.type, car.id, car.label, car.doors, car.meta.revision) == ("Car", 1, "roadster", 2, 1)
    assert isinstance(bike, golden.KitVehiclesBike)
    assert bike.gears == 21


def test_golden_module_refuses_a_selected_rows_shape() -> None:
    golden = _golden()
    (row, *_) = _case_rows("every scalar type, present and null")
    with pytest.raises(_models.ShapeError, match="Meta"):
        golden.KIT_SCALARS.decode(row)


def test_golden_module_holds_enums_by_their_values() -> None:
    golden = _golden()
    assert golden.BillingStatus(3) is golden.BillingStatus.ITS_REFUNDED
    assert golden.Big.HUGE == 9007199254740993
    assert str(golden.BillingKind.CARD.value) == "550e8400-e29b-41d4-a716-446655440000"


def test_golden_module_describes_each_collection() -> None:
    golden = _golden()
    invoices = golden.BILLING_INVOICES
    assert (invoices.name, invoices.primary_key, invoices.temporal) == ("[Billing].[Invoices]", "Id", False)
    assert invoices.fields.total == "[Total]"
    assert golden.ODD_NAMES_LINE_ITEMS.fields.unit_price == "[unit price]"
    assert golden.KIT_CUSTOMERS.temporal
    assert golden.BILLING_PAYMENTS.fields.last4 == "[Last4]"
    assert [collection.name for collection in golden.COLLECTIONS] == sorted(
        collection.name for collection in golden.COLLECTIONS
    )
    assert invoices.columns[-1] == "Meta"
    assert golden.KIT_VEHICLES.columns == ("_type", "Id", "Label", "Meta", "Envelope")


@pytest.mark.parametrize(
    ("name", "written"),
    [
        ("unit price", "[unit price]"),
        ("O'Brien", "[O'Brien]"),
        ("x[y]z", "[x[y]]z]"),
        ("a'b]c'", "[a'b]]c']"),
        ("it''s", "[it''s]"),
        ("]", "[]]]"),
        ("a;b--c", "[a;b--c]"),
    ],
)
def test_names_are_written_with_each_closing_bracket_doubled(name: str, written: str) -> None:
    assert _names.bracketed(name) == written


@pytest.mark.parametrize("name", ["", " ", "\t\u3000", "nul" + chr(0), "lone" + chr(0xD800)])
def test_only_a_name_mql_reads_as_no_name_is_refused(name: str) -> None:
    with pytest.raises(ValueError, match="name"):
        _names.bracketed(name)


@pytest.mark.parametrize(
    ("name", "parts"),
    [
        ("[Kit].[Orders]", ("Kit", "Orders")),
        ("[Big]", ("", "Big")),
        ("[Core.Billing].[Tariff]", ("Core.Billing", "Tariff")),
        ("[Sales [EU]]].[a]]b]", ("Sales [EU]", "a]b")),
        ("[x]].y]", ("", "x].y")),
        ("[Ns].[t]][]", ("Ns", "t][")),
        ("[O'Brien].[it''s]", ("O'Brien", "it''s")),
    ],
)
def test_a_catalog_name_reads_into_its_namespace_and_name(name: str, parts: tuple[str, str]) -> None:
    assert _names.parse_name(name) == parts


@pytest.mark.parametrize("name", ["Kit.Orders", "[Kit].Orders", "[Kit]x", "[Kit].[Orders].[X]", "[]"])
def test_a_catalog_name_of_another_form_is_refused(name: str) -> None:
    with pytest.raises(ValueError, match=r"[Nn]ame"):
        _names.parse_name(name)


def test_the_generator_writes_every_name_the_catalog_holds() -> None:
    catalog = copy.deepcopy(fixture())
    orders = next(entry for entry in catalog["collections"] if entry["Name"] == "[Kit].[Orders]")
    orders["Name"] = "[Kit [EU]]].[O'Brien]]s]"
    orders["Fields"][-1]["FieldPath"] = orders["Fields"][-1]["FieldName"] = "O'Brien"
    text = codegen.generate(catalog, collections=["[kit [eu]]].[o'brien]]s]"])
    assert "class KitEUOBrienS(_models.Model):" in text
    assert '    o_brien: _typing.Final = "[O\'Brien]"' in text
    assert '    "[Kit [EU]]].[O\'Brien]]s]",' in text


def test_the_generator_refuses_a_field_name_mql_reads_as_no_name() -> None:
    catalog = copy.deepcopy(fixture())
    orders = next(entry for entry in catalog["collections"] if entry["Name"] == "[Kit].[Orders]")
    orders["Fields"][-1]["FieldPath"] = orders["Fields"][-1]["FieldName"] = "\u3000"
    with pytest.raises(codegen.CodegenError, match="white space"):
        codegen.generate(catalog, collections=["[Kit].[Orders]"])


_HOSTILE = (
    'a"""b',
    "a'''b",
    "back\\slash",
    "\\N{BULLET}",
    "line\nfeed",
    "carriage\rreturn",
    "next\u0085line",
    "line\u2028separator",
    "right" + chr(0x202E) + "to" + chr(0x2066) + "left",
    "# hash",
    "*/",
    "/* open",
    "-- dash",
    "class",
    "None",
    "True",
    "__proto__",
    "__init__",
    "__class__",
    "constructor",
    "toString",
    "from_row",
    "int",
    "a\u2e2fb",
    "\u0f33",
    "\u0390",
    "\u72b6\u614b",
)
"""Catalog names that would break generated Python if they reached it as written: quotes and backslashes that end or
escape a literal, line terminators and comment delimiters, characters that turn the text's direction, keywords and
constants, special and prototype-like names, builtins, characters no identifier holds, a letter whose upper case Python
normalizes, and an uncased name."""


def _field(name: str, field_type: str = "STRING", **columns: Any) -> dict[str, Any]:
    entry = dict.fromkeys(_catalog_field_keys())
    entry.update(FieldPath=name, FieldName=name, FieldType=field_type, IsNullable=True, SubTypes=[])
    entry.update(IsPrimaryKey=False, IsPolymorphic=False, IsPinned=False, IsComputed=False, IsStoredComputed=False)
    entry.update(columns)
    return entry


def _catalog_field_keys() -> tuple[str, ...]:
    from mnemic.codegen._catalog import FIELD_KEYS

    return tuple(FIELD_KEYS)


def _bracketed(*parts: str) -> str:
    return ".".join(_names.bracketed(part) for part in parts)


def _hostile_catalog() -> dict[str, Any]:
    """Every hostile name as a namespace, a collection, an enum, its label, a field, a default, a subtype and a
    reference target, beside an uncased enum whose name a field of the same name would hide from a later annotation.
    The subtype's own field is named apart from the collection's, as the engine refuses an extension field that is a
    base field's name and a model refuses two fields of one name."""
    collections: list[dict[str, Any]] = []
    enums: list[dict[str, Any]] = []
    for name in _HOSTILE:
        enum = _bracketed(name, name)
        enums.append({"Name": enum, "UnderlyingType": "INT32", "Values": [{"Value": "1", "Description": name}]})
        fields = [
            _field("Id", "INT32", IsNullable=False, IsPrimaryKey=True),
            _field("_type", IsNullable=False),
            _field(name, DefaultValue=f"'{name}'", ReferencedCollection=_bracketed(name, name)),
            _field(f"{name} enum", "INT32", EnumName=enum),
            _field(f"{name} own", "INT32", SubType=name),
        ]
        collections.append(
            {
                "Name": _bracketed(name, name),
                "PrimaryKey": "Id",
                "IsTemporal": False,
                "Discriminator": "_type",
                "SubTypes": [name],
                "Fields": fields,
            }
        )
    shadowed = "\u72b6\u614b"
    enums.append(
        {"Name": _bracketed(shadowed), "UnderlyingType": "INT32", "Values": [{"Value": "1", "Description": "a"}]}
    )
    collections.append(
        {
            "Name": _bracketed("Shadow", "Rows"),
            "PrimaryKey": "Id",
            "IsTemporal": False,
            "Discriminator": None,
            "SubTypes": [],
            "Fields": [
                _field("Id", "INT32", IsNullable=False, IsPrimaryKey=True),
                _field(shadowed),
                _field("Before", "INT32", EnumName=_bracketed(shadowed)),
            ],
        }
    )
    return {
        "serverVersion": 'v"1\n#',
        "database": "it's\r\nhere",
        "schemaLevel": 1,
        "collections": collections,
        "enums": enums,
        "types": [],
    }


def test_a_catalog_of_hostile_names_generates_a_module_that_imports_and_type_checks(tmp_path: pathlib.Path) -> None:
    catalog = _hostile_catalog()
    path = tmp_path / "hostile_names.py"
    source = codegen.generate(catalog)
    assert not any(ord(character) in _names._DIRECTION for character in source)
    path.write_text(source, encoding="utf-8", newline="\n")
    spec = importlib.util.spec_from_file_location("hostile_names", path)
    assert spec is not None
    assert spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules["hostile_names"] = module
    try:
        spec.loader.exec_module(module)
    finally:
        del sys.modules["hostile_names"]
    assert [name for name in module.__all__ if not hasattr(module, name)] == []
    names = {collection.name: collection for collection in module.COLLECTIONS}
    assert set(names) == {entry["Name"] for entry in catalog["collections"]}
    for entry in catalog["collections"]:
        collection = names[entry["Name"]]
        assert collection.model.__doc__.startswith(f"A row of `{entry['Name']}`, as `FROM {entry['Name']}`")
        written = {_names.bracketed(field["FieldName"]) for field in entry["Fields"]}
        declared = vars(type(collection.fields)).items()
        assert {value for key, value in declared if not key.startswith("__")} == written
    stdout, stderr, status = mypy_api.run(["--strict", "--no-incremental", "--cache-dir", str(tmp_path), str(path)])
    assert (status, stderr) == (0, ""), stdout


def test_golden_module_reads_the_defaults_fields_added_to_a_subtype_gave_its_rows() -> None:
    golden = _golden()
    truck, trailer = (
        golden.KIT_FLEET.decode(row) for row in _case_rows("subtype fields added after the rows were written")
    )
    assert (type(truck), truck.axles, truck.payload, truck.note) == (golden.KitFleetTruck, 3, 40, None)
    assert (type(trailer), trailer.length) == (golden.KitFleetTrailer, 12)


def test_golden_module_refuses_null_in_a_subtype_field_declared_not_null() -> None:
    golden = _golden()
    (truck, _) = _case_rows("subtype fields added after the rows were written")
    assert truck.extension is not None
    row = Row(truck.values(), {name: index for index, name in enumerate(truck.keys())}, {**truck.extension})
    assert row.extension is not None
    row.extension["Payload"] = None
    with pytest.raises(_models.ShapeError, match="Payload is NULL"):
        golden.KIT_FLEET.decode(row)


def _exit_status(arguments: list[str]) -> int | str | None:
    """The status the command exits with, whether `main` returns it or raises it as argparse does."""
    try:
        return codegen.main(arguments)
    except SystemExit as exited:
        return exited.code


@pytest.mark.parametrize(
    "arguments",
    [
        pytest.param(["--help"], id="help"),
        pytest.param(["-h"], id="h"),
        pytest.param(["--url", "tcp://sa:pw@h:1/db", "--out", "m.py", "--help"], id="with-valid-options"),
        pytest.param(["--help", "--url", "tcp://sa:pw@h:1/db", "--out", "m.py", "--check"], id="before-valid-options"),
        pytest.param(["--help", "--fingerprint", "00" * 32], id="with-a-fingerprint-beside-a-malformed-environment"),
    ],
)
def test_help_prints_the_options_and_exits_with_0_without_connecting(
    arguments: list[str], monkeypatch: pytest.MonkeyPatch, tmp_path: pathlib.Path, capsys: pytest.CaptureFixture[str]
) -> None:
    """`--help` checks the options given beside it, but neither the options the command requires nor the environment,
    so a malformed `MNEMIC_URL` or `MNEMIC_TLS_FINGERPRINT` does not refuse it."""
    monkeypatch.setattr(_cli, "connect", _no_connection)
    monkeypatch.setenv("MNEMIC_URL", "")
    monkeypatch.setenv("MNEMIC_TLS_FINGERPRINT", "00")
    monkeypatch.chdir(tmp_path)
    assert _exit_status(arguments) == 0
    printed = capsys.readouterr()
    assert printed.out.startswith("usage: mnemic-codegen")
    for option in (
        "--help",
        "--url",
        "--out",
        "--namespace",
        "--collection",
        "--database",
        "--fingerprint",
        "--ca-file",
    ):
        assert option in printed.out
    assert printed.err == ""
    assert list(tmp_path.iterdir()) == []


@pytest.mark.parametrize(
    "arguments",
    [
        pytest.param(["--bogus", "--help"], id="unknown-before"),
        pytest.param(["--help", "--bogus"], id="unknown-after"),
        pytest.param(["--help", "--ur", "tcp://sa:pw@h:1/db"], id="abbreviated"),
        pytest.param(["--help", "--out"], id="value-missing"),
        pytest.param(["--out", "--help"], id="value-missing-before"),
        pytest.param(["--help=yes"], id="help-with-a-value"),
        pytest.param(["--help", "--check=yes"], id="check-with-a-value"),
        pytest.param(["--help", "extra"], id="argument"),
        pytest.param(["--help", "--url="], id="empty-url"),
        pytest.param(["--help", "--url", "http://h/db"], id="url-scheme"),
        pytest.param(["--help", "--url", "tcp://sa:pw@h:1/"], id="url-without-database"),
        pytest.param(["--help", "--out="], id="empty-out"),
        pytest.param(["--help", "--fingerprint", "00"], id="fingerprint"),
        pytest.param(["--help", "--fingerprint="], id="empty-fingerprint"),
        pytest.param(
            ["--help", "--url", "tcp://sa:pw@h:1/db", "--fingerprint", "00" * 32], id="fingerprint-without-tls"
        ),
        pytest.param(["--help", "--fingerprint", "00" * 32, "--ca-file", "missing.pem"], id="fingerprint-and-ca-file"),
        pytest.param(["--help", "--ca-file", "missing.pem"], id="ca-file"),
        pytest.param(["--help", "--collection", "[Orders]"], id="collection"),
        pytest.param(["--help", "--namespace", "\u3000"], id="namespace"),
        pytest.param(["--help", "--database", " "], id="database"),
        pytest.param(["--help", "--out", "m.py", "--database", "a", "--database", "b"], id="several"),
    ],
)
def test_an_option_the_command_refuses_wins_over_help(
    arguments: list[str], monkeypatch: pytest.MonkeyPatch, tmp_path: pathlib.Path, capsys: pytest.CaptureFixture[str]
) -> None:
    """Beside an unknown option, one given without its value or one whose value is malformed, `--help` exits with 2 as
    the command would without it (the conventions page's code generation)."""
    monkeypatch.setattr(_cli, "connect", _no_connection)
    monkeypatch.chdir(tmp_path)
    assert _exit_status(arguments) == 2
    printed = capsys.readouterr()
    assert printed.out == ""
    assert printed.err
    assert list(tmp_path.iterdir()) == []
