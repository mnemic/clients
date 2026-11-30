# SPDX-License-Identifier: Apache-2.0
"""The value types the client reads and binds that Python's own types cannot hold exactly.

`DateTime` keeps a `DATETIME`'s 100-nanosecond instant and its offset, `TimeOnly` a `TIMEONLY`'s 100-nanosecond ticks,
and `PinnedReference` a pinned reference's key and revision. A conversion to `datetime.datetime` or `datetime.time`,
which hold microseconds, is an explicit call that refuses a value it would change unless it is asked to round.
`Typed` binds a value as a named MQL type when its Python type alone does not say which.
"""

from __future__ import annotations

import datetime as _dt
import decimal
import enum
import re
import uuid
from typing import Final, NamedTuple, SupportsIndex, TypeAlias

__all__ = [
    "MAX_TICKS",
    "TICKS_PER_DAY",
    "TICKS_PER_MICROSECOND",
    "TICKS_PER_SECOND",
    "UNIX_EPOCH_TICKS",
    "DateTime",
    "MqlType",
    "PinnedKey",
    "PinnedReference",
    "SessionState",
    "TimeOnly",
    "Typed",
]

TICKS_PER_MICROSECOND: Final = 10
"""A tick is 100 nanoseconds."""
TICKS_PER_SECOND: Final = 10_000_000
TICKS_PER_MINUTE: Final = 600_000_000
TICKS_PER_DAY: Final = 864_000_000_000
MAX_TICKS: Final = 3_155_378_975_999_999_999
"""The last tick of 9999-12-31, counted from 0001-01-01T00:00:00."""
UNIX_EPOCH_TICKS: Final = 621_355_968_000_000_000
"""1970-01-01T00:00:00Z in ticks since 0001-01-01T00:00:00Z."""
MAX_OFFSET_MINUTES: Final = 840
"""A `DATETIME` offset lies from -14:00 to +14:00."""

_EPOCH = _dt.datetime(1, 1, 1)
"""The naive origin of the tick count, 0001-01-01T00:00:00."""


class MqlType(enum.IntEnum):
    """An MQL field type, named as MQL declares it; its value is the type's byte in a result schema."""

    BOOL = 0x00
    INT32 = 0x01
    INT64 = 0x02
    FLOAT64 = 0x03
    DECIMAL = 0x04
    GUID = 0x05
    DATETIME = 0x06
    DATEONLY = 0x07
    TIMEONLY = 0x08
    INT8 = 0x09
    INT16 = 0x0A
    FLOAT32 = 0x0B
    STRING = 0x0C
    BYTES = 0x0D
    OBJECT = 0x0E
    ARRAY = 0x0F
    VECTOR = 0x10

    @property
    def width(self) -> int | None:
        """The type's width in a row's fixed-width region, or `None` for a type of the variable-width region."""
        return _WIDTHS.get(self)

    def __str__(self) -> str:
        return self.name


_WIDTHS: Final[dict[MqlType, int]] = {
    MqlType.BOOL: 1,
    MqlType.INT8: 1,
    MqlType.INT16: 2,
    MqlType.INT32: 4,
    MqlType.FLOAT32: 4,
    MqlType.DATEONLY: 4,
    MqlType.INT64: 8,
    MqlType.FLOAT64: 8,
    MqlType.TIMEONLY: 8,
    MqlType.DATETIME: 10,
    MqlType.DECIMAL: 16,
    MqlType.GUID: 16,
}


class SessionState(enum.IntFlag):
    """What a session holds once a request settled, as every terminal answer reports it."""

    NONE = 0
    TRANSACTION = 0x01
    """A transaction it began, abort-only or not, or one it lost, which refuses its statements until `ROLLBACK`."""
    JOINED_TRANSACTION = 0x02
    """Another session's transaction it joined, which only that session ends."""
    MIGRATION = 0x04
    """A migration begun with `BEGIN MIGRATION`."""
    SETTINGS = 0x08
    """Settings `SET` changed: the statement timeout or a session parameter."""
    SUBSCRIPTIONS = 0x10
    """One or more subscriptions the server has not begun to end on its own."""


class Typed(NamedTuple):
    """A value bound as the MQL type named, where the value's Python type alone does not say which.

    `Typed(MqlType.INT32, 7)` binds the `INT32` 7, where a plain `7` binds an `INT64`. `Typed(MqlType.FLOAT32, x)`
    refuses a float that is not exactly a `FLOAT32`. `OBJECT`, `ARRAY` and pinned references have no parameter
    encoding: write them as MQL text, with parameters for their scalars.
    """

    type: MqlType
    value: object


PinnedKey: TypeAlias = int | str | bytes | uuid.UUID
"""The key of a pinned reference: one of the primary-key types."""


class PinnedReference(NamedTuple):
    """A pinned reference: the key of a document and the revision of it the reference was written against."""

    key: PinnedKey
    revision: int


def _check_rounding(rounding: str | None) -> None:
    if rounding is not None and rounding not in _ROUNDINGS:
        raise ValueError(f"Unknown rounding {rounding!r}: use one of the decimal module's ROUND_* constants.")


_ROUNDINGS: Final = frozenset(
    {
        decimal.ROUND_CEILING,
        decimal.ROUND_DOWN,
        decimal.ROUND_FLOOR,
        decimal.ROUND_HALF_DOWN,
        decimal.ROUND_HALF_EVEN,
        decimal.ROUND_HALF_UP,
        decimal.ROUND_UP,
        decimal.ROUND_05UP,
    }
)


def _ticks_to_microseconds(ticks: int, rounding: str | None, what: str) -> int:
    whole, rest = divmod(ticks, TICKS_PER_MICROSECOND)
    if rest == 0:
        return whole
    if rounding is None:
        raise ValueError(
            f"The {what} has {rest} ticks of 100 ns below a microsecond, which Python's type cannot hold; "
            "pass rounding= (a decimal.ROUND_* constant) to round it."
        )
    rounded = decimal.Decimal(ticks).scaleb(-1).quantize(decimal.Decimal(1), rounding=rounding)
    return int(rounded)


def _fraction_text(ticks_in_second: int) -> str:
    return f"{ticks_in_second:07d}"


_DATETIME_TEXT = re.compile(
    r"(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,7}))?(?:(Z)|([+-])(\d{2}):(\d{2}))",
    re.ASCII,
)
_TIME_TEXT = re.compile(r"(\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,7}))?", re.ASCII)


class DateTime:
    """A `DATETIME`: an instant in ticks of 100 nanoseconds since 0001-01-01T00:00:00Z, and its UTC offset in minutes.

    The instant is what MQL compares and orders, so two values with the same instant are equal, as two aware
    `datetime.datetime` values are; the offset keeps the wall clock the value was written in, as a `decimal.Decimal`
    keeps its scale. `to_datetime()` converts to Python's type, which holds microseconds, and refuses a value with
    sub-microsecond ticks unless asked to round.
    """

    __slots__ = ("_offset", "_ticks")

    _ticks: int
    _offset: int

    def __init__(self, utc_ticks: SupportsIndex, offset_minutes: SupportsIndex = 0) -> None:
        ticks = int(utc_ticks.__index__())
        offset = int(offset_minutes.__index__())
        if not 0 <= ticks <= MAX_TICKS:
            raise ValueError(f"A DATETIME instant lies from 0 to {MAX_TICKS} ticks, not {ticks}.")
        if not -MAX_OFFSET_MINUTES <= offset <= MAX_OFFSET_MINUTES:
            raise ValueError(f"A DATETIME offset lies from -840 to 840 minutes, not {offset}.")
        local = ticks + offset * TICKS_PER_MINUTE
        if not 0 <= local <= MAX_TICKS:
            raise ValueError("The DATETIME's wall clock, its instant moved by its offset, lies outside 0001 to 9999.")
        self._ticks = ticks
        self._offset = offset

    @classmethod
    def from_datetime(cls, value: _dt.datetime) -> DateTime:
        """The `DATETIME` of an aware `datetime.datetime`, with its offset in whole minutes.

        A naive `datetime` is refused, since no offset can be assumed for it.
        """
        offset = value.utcoffset()
        if offset is None:
            raise ValueError("A naive datetime has no offset; give it a tzinfo, such as datetime.UTC.")
        minutes, rest = divmod(offset, _dt.timedelta(minutes=1))
        if rest:
            raise ValueError(f"A DATETIME offset is whole minutes; {offset} is not.")
        local = (value.replace(tzinfo=None, fold=0) - _EPOCH) // _dt.timedelta(microseconds=1) * TICKS_PER_MICROSECOND
        return cls(local - minutes * TICKS_PER_MINUTE, minutes)

    @classmethod
    def from_unix_ticks(cls, ticks_since_epoch: int, offset_minutes: int = 0) -> DateTime:
        """The `DATETIME` that many ticks of 100 ns after 1970-01-01T00:00:00Z."""
        return cls(ticks_since_epoch + UNIX_EPOCH_TICKS, offset_minutes)

    @classmethod
    def fromisoformat(cls, text: str) -> DateTime:
        """Read `yyyy-MM-ddTHH:mm:ss[.fffffff](Z|±HH:mm)`, the form `isoformat()` writes, with up to seven digits."""
        match = _DATETIME_TEXT.fullmatch(text)
        if match is None:
            raise ValueError(f"Not a DATETIME in ISO 8601 with an offset: {text!r}.")
        year, month, day, hour, minute, second = (int(match.group(i)) for i in range(1, 7))
        fraction = int((match.group(7) or "").ljust(7, "0"))
        if match.group(8):
            offset = 0
        else:
            sign = -1 if match.group(9) == "-" else 1
            offset_hours, offset_minutes = int(match.group(10)), int(match.group(11))
            if offset_minutes >= 60:
                raise ValueError(f"Not a DATETIME offset: {text!r}.")
            offset = sign * (offset_hours * 60 + offset_minutes)
        day_ticks = ((hour * 60 + minute) * 60 + second) * TICKS_PER_SECOND + fraction
        if hour > 23 or minute > 59 or second > 59:
            raise ValueError(f"Not a DATETIME time of day: {text!r}.")
        local = (_dt.date(year, month, day).toordinal() - 1) * TICKS_PER_DAY + day_ticks
        return cls(local - offset * TICKS_PER_MINUTE, offset)

    @property
    def utc_ticks(self) -> int:
        """The instant, in ticks of 100 ns since 0001-01-01T00:00:00Z."""
        return self._ticks

    @property
    def offset_minutes(self) -> int:
        """The offset from UTC of the wall clock the value was written in, in whole minutes."""
        return self._offset

    @property
    def offset(self) -> _dt.timedelta:
        """The offset from UTC as a `datetime.timedelta`."""
        return _dt.timedelta(minutes=self._offset)

    @property
    def local_ticks(self) -> int:
        """The wall clock, in ticks of 100 ns since 0001-01-01T00:00:00 of that clock."""
        return self._ticks + self._offset * TICKS_PER_MINUTE

    @property
    def unix_ticks(self) -> int:
        """The instant in ticks of 100 ns since 1970-01-01T00:00:00Z, negative before it."""
        return self._ticks - UNIX_EPOCH_TICKS

    def to_datetime(self, *, rounding: str | None = None) -> _dt.datetime:
        """The aware `datetime.datetime` of the wall clock and offset.

        A value with ticks below a microsecond is refused unless `rounding` names a `decimal.ROUND_*` mode, and a value
        that rounds past 9999-12-31T23:59:59.999999 is refused.
        """
        _check_rounding(rounding)
        micros = _ticks_to_microseconds(self.local_ticks, rounding, "DATETIME")
        try:
            local = _EPOCH + _dt.timedelta(microseconds=micros)
        except OverflowError as error:
            raise ValueError("The DATETIME rounds past the last datetime Python holds.") from error
        zone = _dt.UTC if self._offset == 0 else _dt.timezone(_dt.timedelta(minutes=self._offset))
        return local.replace(tzinfo=zone)

    def isoformat(self) -> str:
        """`yyyy-MM-ddTHH:mm:ss.fffffff±HH:mm`: seven fraction digits and the offset, as the kit writes it."""
        days, day_ticks = divmod(self.local_ticks, TICKS_PER_DAY)
        date = _dt.date.fromordinal(days + 1)
        seconds, fraction = divmod(day_ticks, TICKS_PER_SECOND)
        minutes, second = divmod(seconds, 60)
        hour, minute = divmod(minutes, 60)
        sign = "-" if self._offset < 0 else "+"
        offset_hours, offset_minutes = divmod(abs(self._offset), 60)
        return (
            f"{date.isoformat()}T{hour:02d}:{minute:02d}:{second:02d}.{_fraction_text(fraction)}"
            f"{sign}{offset_hours:02d}:{offset_minutes:02d}"
        )

    def same_as(self, other: DateTime) -> bool:
        """Whether both the instant and the offset are equal, so the two travel as the same bytes."""
        return self._ticks == other._ticks and self._offset == other._offset

    def __eq__(self, other: object) -> bool:
        if isinstance(other, DateTime):
            return self._ticks == other._ticks
        return NotImplemented

    def __lt__(self, other: DateTime) -> bool:
        if isinstance(other, DateTime):
            return self._ticks < other._ticks
        return NotImplemented

    def __le__(self, other: DateTime) -> bool:
        if isinstance(other, DateTime):
            return self._ticks <= other._ticks
        return NotImplemented

    def __gt__(self, other: DateTime) -> bool:
        if isinstance(other, DateTime):
            return self._ticks > other._ticks
        return NotImplemented

    def __ge__(self, other: DateTime) -> bool:
        if isinstance(other, DateTime):
            return self._ticks >= other._ticks
        return NotImplemented

    def __hash__(self) -> int:
        return hash(("DateTime", self._ticks))

    def __repr__(self) -> str:
        return f"mnemic.DateTime({self.isoformat()!r})"

    def __str__(self) -> str:
        return self.isoformat()

    def __reduce__(self) -> tuple[object, ...]:
        return (DateTime, (self._ticks, self._offset))


class TimeOnly:
    """A `TIMEONLY`: a time of day in ticks of 100 nanoseconds since midnight, from 0 to 863,999,999,999.

    `to_time()` converts to `datetime.time`, which holds microseconds, and refuses a value with sub-microsecond ticks
    unless asked to round.
    """

    __slots__ = ("_ticks",)

    _ticks: int

    MAX_TICKS: Final = TICKS_PER_DAY - 1

    def __init__(self, ticks: SupportsIndex) -> None:
        value = int(ticks.__index__())
        if not 0 <= value < TICKS_PER_DAY:
            raise ValueError(f"A TIMEONLY lies from 0 to {TICKS_PER_DAY - 1} ticks, not {value}.")
        self._ticks = value

    @classmethod
    def from_time(cls, value: _dt.time) -> TimeOnly:
        """The `TIMEONLY` of a naive `datetime.time`; an aware time is refused, since a `TIMEONLY` has no offset."""
        if value.tzinfo is not None:
            raise ValueError("A TIMEONLY has no offset; pass a time without a tzinfo.")
        seconds = (value.hour * 60 + value.minute) * 60 + value.second
        return cls(seconds * TICKS_PER_SECOND + value.microsecond * TICKS_PER_MICROSECOND)

    @classmethod
    def fromisoformat(cls, text: str) -> TimeOnly:
        """Read `HH:mm:ss[.fffffff]`, the form `isoformat()` writes, with up to seven fraction digits."""
        match = _TIME_TEXT.fullmatch(text)
        if match is None:
            raise ValueError(f"Not a TIMEONLY: {text!r}.")
        hour, minute, second = int(match.group(1)), int(match.group(2)), int(match.group(3))
        if hour > 23 or minute > 59 or second > 59:
            raise ValueError(f"Not a TIMEONLY: {text!r}.")
        fraction = int((match.group(4) or "").ljust(7, "0"))
        return cls(((hour * 60 + minute) * 60 + second) * TICKS_PER_SECOND + fraction)

    @property
    def ticks(self) -> int:
        """Ticks of 100 ns since midnight."""
        return self._ticks

    def to_time(self, *, rounding: str | None = None) -> _dt.time:
        """The `datetime.time`, refusing sub-microsecond ticks unless `rounding` names a `decimal.ROUND_*` mode.

        A value that rounds up to midnight is refused, since `datetime.time` stops at 23:59:59.999999.
        """
        _check_rounding(rounding)
        micros = _ticks_to_microseconds(self._ticks, rounding, "TIMEONLY")
        if micros >= 86_400_000_000:
            raise ValueError("The TIMEONLY rounds up to midnight, which datetime.time cannot hold.")
        seconds, microsecond = divmod(micros, 1_000_000)
        minutes, second = divmod(seconds, 60)
        hour, minute = divmod(minutes, 60)
        return _dt.time(hour, minute, second, microsecond)

    def isoformat(self) -> str:
        """`HH:mm:ss.fffffff`, seven fraction digits, as the conformance kit writes it."""
        seconds, fraction = divmod(self._ticks, TICKS_PER_SECOND)
        minutes, second = divmod(seconds, 60)
        hour, minute = divmod(minutes, 60)
        return f"{hour:02d}:{minute:02d}:{second:02d}.{_fraction_text(fraction)}"

    def __eq__(self, other: object) -> bool:
        if isinstance(other, TimeOnly):
            return self._ticks == other._ticks
        return NotImplemented

    def __lt__(self, other: TimeOnly) -> bool:
        if isinstance(other, TimeOnly):
            return self._ticks < other._ticks
        return NotImplemented

    def __le__(self, other: TimeOnly) -> bool:
        if isinstance(other, TimeOnly):
            return self._ticks <= other._ticks
        return NotImplemented

    def __gt__(self, other: TimeOnly) -> bool:
        if isinstance(other, TimeOnly):
            return self._ticks > other._ticks
        return NotImplemented

    def __ge__(self, other: TimeOnly) -> bool:
        if isinstance(other, TimeOnly):
            return self._ticks >= other._ticks
        return NotImplemented

    def __hash__(self) -> int:
        return hash(("TimeOnly", self._ticks))

    def __repr__(self) -> str:
        return f"mnemic.TimeOnly({self.isoformat()!r})"

    def __str__(self) -> str:
        return self.isoformat()

    def __reduce__(self) -> tuple[object, ...]:
        return (TimeOnly, (self._ticks,))
