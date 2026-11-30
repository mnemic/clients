# SPDX-License-Identifier: Apache-2.0
"""Naming the databases and users an integration run creates, and the URLs that reach them."""

from __future__ import annotations

import urllib.parse
import uuid


def with_database(url: str, db_name: str) -> str:
    """The URL with its database segment set; an empty name gives a server-level connection."""
    parts = urllib.parse.urlsplit(url)
    return urllib.parse.urlunsplit(parts._replace(path="/" + urllib.parse.quote(db_name, safe="")))


def unique_name(prefix: str) -> str:
    """A name no other run uses."""
    return f"{prefix}_{uuid.uuid4().hex[:12]}"
