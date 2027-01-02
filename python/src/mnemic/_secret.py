# SPDX-License-Identifier: Apache-2.0
"""A password in the options the client holds, which nothing but `reveal` shows."""

from __future__ import annotations

import hmac
from collections.abc import Callable
from typing import Final, NoReturn, TypeVar

__all__ = ["Secret", "bare"]

E = TypeVar("E", bound=BaseException)


class Secret:
    """A password, or a URL that holds one.

    Its representation, a dataclass turned into a dictionary, a debugger's list of attributes and a traceback's
    variables show that there is one and not what it is. A copy is the secret itself, and a pickle is refused: one that
    left the password out would connect without it, and one that held it would be a file with a password in it.
    """

    __slots__ = ("_kept",)

    def __init__(self, value: str | bytes | Secret) -> None:
        # Behind a function, since a debugger lists what an attribute holds.
        self._kept: Final[Callable[[], str | bytes]] = value._kept if isinstance(value, Secret) else lambda: value

    def reveal(self) -> str | bytes:
        """The secret itself."""
        return self._kept()

    @property
    def text(self) -> str:
        """The secret, which is text."""
        value = self._kept()
        if not isinstance(value, str):
            raise TypeError(f"A password is a str, not {type(value).__name__}.")
        return value

    def _bytes(self) -> bytes:
        value = self._kept()
        return value if isinstance(value, bytes) else value.encode("utf-8", errors="surrogatepass")

    def __bool__(self) -> bool:
        return bool(self._kept())

    def __eq__(self, other: object) -> bool:
        if not isinstance(other, Secret):
            return NotImplemented
        same_kind = isinstance(self._kept(), bytes) == isinstance(other._kept(), bytes)
        return same_kind and hmac.compare_digest(self._bytes(), other._bytes())

    def __hash__(self) -> int:
        return hash(self._kept())

    def __repr__(self) -> str:
        return "<secret>"

    def __copy__(self) -> Secret:
        return self

    def __deepcopy__(self, memo: dict[int, object]) -> Secret:
        return self

    def __reduce__(self) -> NoReturn:
        raise TypeError("A password is not pickled: give it again where the options are read.")


def bare(error: E) -> E:
    """An error of the client's own reading of a URL or a password, without the frames it came through and the errors
    behind it, whose variables hold what was read."""
    error.__cause__ = error.__context__ = None
    return error.with_traceback(None)
