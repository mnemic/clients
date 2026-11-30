# SPDX-License-Identifier: Apache-2.0
"""Every URL of the kit's `urls.json`: each accepted one read to its parts, its certificate fingerprint as the bytes it
names among them, and each refused one refused before any connection, naming the rule it breaks."""

from __future__ import annotations

import ipaddress
from typing import Any

import pytest

from mnemic import UrlError
from mnemic._url import parse_url
from mnemic.protocol.schema import is_blank
from support.kit import load

KIT = load("urls.json")


def _ids(entry: dict[str, Any]) -> str:
    return str(entry["name"])


@pytest.mark.parametrize("entry", KIT["accepted"], ids=_ids)
def test_accepted_url_reads_to_its_parts(entry: dict[str, Any]) -> None:
    address = parse_url(entry["url"])
    assert ("tcps" if address.tls else "tcp") == entry["scheme"]
    assert (address.user, address.password) == (entry["user"], entry["password"])
    if ":" in entry["host"]:
        assert ipaddress.IPv6Address(address.host) == ipaddress.IPv6Address(entry["host"])
    else:
        assert address.host == entry["host"]
    assert (address.port, address.db_name) == (entry["port"], entry["database"])
    assert is_blank(address.db_name) is entry["serverLevel"]
    expected = entry["fingerprint"]
    assert address.fingerprint == (None if expected is None else bytes.fromhex(expected))


@pytest.mark.parametrize("entry", KIT["refused"], ids=_ids)
def test_refused_url_names_the_rule_it_breaks(entry: dict[str, Any]) -> None:
    with pytest.raises(UrlError) as refused:
        parse_url(entry["url"])
    assert refused.value.rule == entry["rule"]
