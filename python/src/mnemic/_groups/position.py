# SPDX-License-Identifier: Apache-2.0
"""Positions: the text an application passes on, and what a pool remembers of its own writes."""

from __future__ import annotations

import re
import uuid
from dataclasses import dataclass
from typing import Final

from mnemic.protocol.group import ascii_lower

__all__ = ["OwnWrites", "Position", "parse_position", "same_database"]

_TEXT: Final = re.compile(
    r"([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}):(0|[1-9][0-9]{0,18}):(.+)", re.DOTALL | re.ASCII
)
_MAX_VALUE: Final = 0x7FFFFFFFFFFFFFFF


@dataclass(frozen=True, slots=True)
class Position:
    """A position of one database of one group, a number that rises with its writes."""

    group: uuid.UUID
    value: int
    database: str

    def __str__(self) -> str:
        return f"{self.group}:{self.value}:{self.database}"


def parse_position(text: str) -> Position | None:
    """The position `text` names, or `None` when it is of another form."""
    match = _TEXT.fullmatch(text)
    if match is None or int(match[2]) > _MAX_VALUE or not uuid.UUID(match[1]).int:
        return None
    return Position(uuid.UUID(match[1]), int(match[2]), match[3])


def same_database(one: str, other: str) -> bool:
    """Whether two names are one database's: they may differ in the case of ASCII letters."""
    return ascii_lower(one) == ascii_lower(other)


class _Known:
    __slots__ = ("highest", "lost_at")

    def __init__(self) -> None:
        self.highest: int | None = None
        self.lost_at: float | None = None


class OwnWrites:
    """The highest position any answer reported, for each database, and since when a write's position is unknown."""

    def __init__(self) -> None:
        self._databases: dict[str, _Known] = {}
        self._forgot_at = float("-inf")

    def _of(self, database: str) -> _Known:
        return self._databases.setdefault(ascii_lower(database), _Known())

    def answered(self, database: str, value: int, current: bool, sent_at: float) -> None:
        """An answer to a statement sent at `sent_at` reported a position, which with `current` covers every write that
        was acknowledged before it."""
        if sent_at < self._forgot_at:
            return
        known = self._of(database)
        if known.highest is None or value > known.highest:
            known.highest = value
        # A statement already under way when the loss was learned may not cover the lost write.
        if current and known.lost_at is not None and sent_at > known.lost_at:
            known.lost_at = None

    def lost(self, database: str, now: float) -> None:
        """A write's position is unknown."""
        self._of(database).lost_at = now

    def forget(self, now: float) -> None:
        """The group started again: the positions known count no more, nor do those of statements sent before."""
        self._databases.clear()
        self._forgot_at = now

    def highest(self, database: str) -> int | None:
        """The highest position known."""
        known = self._databases.get(ascii_lower(database))
        return None if known is None else known.highest

    def is_lost(self, database: str) -> bool:
        """Whether the position of a write is unknown, so that only current data is sure to show it."""
        known = self._databases.get(ascii_lower(database))
        return known is not None and known.lost_at is not None
