# SPDX-License-Identifier: Apache-2.0
"""Every URL of the kit's `urls.json`: each accepted one read to its parts, its certificate fingerprint as the bytes it
names among them, and each refused one refused before any connection, naming the rule it breaks."""

from __future__ import annotations

import contextlib
import ipaddress
from typing import Any

import pytest

from mnemic import UrlError
from mnemic._url import parse_url
from mnemic.protocol.group import address_key
from mnemic.protocol.schema import is_blank
from support.kit import load

KIT = load("urls.json")


def _ids(entry: dict[str, Any]) -> str:
    return str(entry["name"])


@pytest.mark.parametrize("entry", KIT["accepted"], ids=_ids)
def test_accepted_url_reads_to_its_parts(entry: dict[str, Any]) -> None:
    address = parse_url(entry["url"])
    assert ("tcps" if address.tls else "tcp") == entry["scheme"]
    password = None if address.password is None else address.password.reveal()
    assert (address.user, password) == (entry["user"], entry["password"])
    if ":" in entry["host"]:
        assert ipaddress.IPv6Address(address.host) == ipaddress.IPv6Address(entry["host"])
    else:
        assert address.host == entry["host"]
    assert (address.port, address.db_name) == (entry["port"], entry["database"])
    assert is_blank(address.db_name) is entry["serverLevel"]
    expected = entry["fingerprint"]
    assert address.fingerprint == (None if expected is None else bytes.fromhex(expected))
    named = entry.get("fingerprints", [expected] if expected else [])
    assert address.fingerprints == tuple(bytes.fromhex(fingerprint) for fingerprint in named)


@pytest.mark.parametrize("entry", KIT["accepted"], ids=_ids)
def test_accepted_url_reads_to_its_servers(entry: dict[str, Any]) -> None:
    address = parse_url(entry["url"])
    first = {"host": entry["host"], "port": entry["port"]}
    assert [address_key(*each) for each in address.addresses] == [
        address_key(each["host"], each["port"]) for each in entry.get("addresses", [first])
    ]
    assert (address.reads, address.staleness_ms, address.direct) == (
        entry.get("reads"),
        entry.get("stalenessMs"),
        entry.get("direct"),
    )
    assert (None if address.group is None else str(address.group)) == entry.get("group")


@pytest.mark.parametrize("entry", KIT["refused"], ids=_ids)
def test_refused_url_names_the_rule_it_breaks(entry: dict[str, Any]) -> None:
    with pytest.raises(UrlError) as refused:
        parse_url(entry["url"])
    assert refused.value.rule == entry["rule"]


@pytest.mark.parametrize("mark", ["/", "?", "#", ",", ":", "@", "%", "[", "]"])
def test_a_refusal_quotes_nothing_of_the_password(mark: str) -> None:
    """A mark a password holds without its percent-encoding shifts the rest of it into the host, the port or the
    query, so a refusal quotes none of them."""
    for url in (f"tcp://app:hush{mark}hush@db.test/shop", f"tcp://app:1{mark}hush{mark}hush@db.test,b.test/shop"):
        with contextlib.suppress(UrlError):
            parse_url(url)
            continue
        with pytest.raises(UrlError) as refused:
            parse_url(url)
        assert "hush" not in str(refused.value)
