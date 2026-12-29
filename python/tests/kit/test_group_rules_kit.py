# SPDX-License-Identifier: Apache-2.0
"""The kit's `group-rules.json`: every trace of a client with background work, the tables of what is sent again, whole,
and the positions as text."""

from __future__ import annotations

import itertools
from typing import Any

import pytest

from mnemic._groups.position import Position, parse_position
from mnemic._groups.repeats import Attempt, End, Next, Work, after_asking, what_follows
from mnemic._groups.servers import TIMERS
from mnemic.errors import ErrorClass
from support.group_traces import TracePlayer, group_of, timers_of
from support.kit import load

KIT = load("group-rules.json")
TRACES = [trace for trace in KIT["traces"] if trace.get("options", {}).get("watches", True)]
"""The traces of a client that always has background work, as both of this package's have."""

CLASSES: dict[str, ErrorClass | None] = {each.mql_name: each for each in ErrorClass} | {"unknown": None}


def test_the_timers_are_the_pages() -> None:
    assert timers_of(KIT["timers"]) == TIMERS


@pytest.mark.parametrize("trace", TRACES, ids=[trace["name"] for trace in TRACES])
def test_trace(trace: dict[str, Any]) -> None:
    TracePlayer(trace, timers_of(KIT["timers"])).play()


def _attempts(work: Work) -> list[tuple[dict[str, Any], Attempt]]:
    """Every combination of an attempt's facts, those that mean nothing for it left out, in the kit's members."""
    found: list[tuple[dict[str, Any], Attempt]] = []
    for end, rows, commit_written in itertools.product(End, (False, True), (False, True)):
        if commit_written and (work is not Work.TRANSACTION or end not in (End.ANSWERED, End.LOST)):
            continue
        facts = {"work": work.value, "end": end.value, "rows": rows, "commitWritten": commit_written}
        if end is not End.ANSWERED:
            found.append((facts, Attempt(work, end, rows=rows, commit_written=commit_written)))
            continue
        refusals = (False, True) if work is Work.DECLARED_READ else (False,)
        for name, outcome, refused in itertools.product(CLASSES, (0, 1, None), refusals):
            answered = {**facts, "class": name, "outcome": outcome, "refusedUser": refused}
            found.append((answered, Attempt(work, end, CLASSES[name], outcome, refused, rows, commit_written)))
    return found


@pytest.mark.parametrize("work", [each for each in Work if each is not Work.BATCH])
def test_what_is_sent_again(work: Work) -> None:
    for facts, attempt in _attempts(work):
        rows = [
            row
            for row in KIT["sentAgain"]
            if all(
                facts.get(member) in value if isinstance(value, list) else facts.get(member) == value
                for member, value in row.items()
                if member != "next"
            )
        ]
        assert len(rows) == 1, facts
        assert what_follows(attempt) is Next(rows[0]["next"]), facts


def test_which_answers_say_nothing_about_the_server() -> None:
    """Such a server does not go last, which `Next.AGAIN` alone leaves out."""
    for name, error_class in CLASSES.items():
        follows = what_follows(Attempt(Work.TRANSACTION, End.ANSWERED, error_class, 0))
        assert (follows is Next.AGAIN) is (name in KIT["keepsServer"]), name
    for work, end in itertools.product(Work, End):
        if end is not End.ANSWERED:
            assert what_follows(Attempt(work, end)) is not Next.AGAIN


@pytest.mark.parametrize("end", End)
@pytest.mark.parametrize("outcome", [None, 0, 1])
def test_a_batch_that_may_commit_itself_is_sent_again_only_when_nothing_was_written(
    end: End, outcome: int | None
) -> None:
    """The table of the kit leaves such a batch out."""
    for error_class in (*ErrorClass, None):
        follows = what_follows(Attempt(Work.BATCH, end, error_class, outcome))
        assert follows is (Next.UNCOUNTED if end is End.NOT_WRITTEN else Next.FAIL)


def test_what_follows_the_question_about_a_transaction() -> None:
    for row in KIT["settled"]:
        if "answer" in row:
            assert after_asking(row["answer"]).value == row["next"], row
        elif "refused" in row:
            for name in row["refused"]:
                error_class = CLASSES[name] or ErrorClass.INTERNAL
                assert after_asking(refused=error_class).value == row["next"], name
        else:
            assert after_asking(lost="lost" in row).value == row["next"], row


@pytest.mark.parametrize("entry", KIT["positions"], ids=[repr(entry["text"]) for entry in KIT["positions"]])
def test_position_as_text(entry: dict[str, Any]) -> None:
    position = parse_position(entry["text"])
    if entry.get("valid", True):
        assert position == Position(group_of(entry["group"]), int(entry["value"]), entry["database"])
        assert str(position) == entry["text"]
    else:
        assert position is None
