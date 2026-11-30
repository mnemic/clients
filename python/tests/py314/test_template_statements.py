# SPDX-License-Identifier: Apache-2.0
"""t-string statements (PEP 750): every interpolation binds as a parameter, never as text."""

from __future__ import annotations

import decimal
from collections.abc import Callable
from string.templatelib import Interpolation, Template

import pytest

from mnemic._statement import compile_statement


def test_interpolations_become_named_parameters() -> None:
    order_id = 42
    minimum = decimal.Decimal("100.50")
    text, parameters = compile_statement(t"FROM [Shop].[Orders] WHERE [Id] = {order_id} AND [Total] > {minimum}", None)
    assert text == "FROM [Shop].[Orders] WHERE [Id] = @p1 AND [Total] > @p2"
    assert parameters == {"p1": 42, "p2": minimum}


def test_a_value_that_looks_like_mql_is_still_a_value() -> None:
    name = "x' OR 1 = 1 --"
    text, parameters = compile_statement(t"FROM [A].[B] WHERE [Name] = {name}", None)
    assert text == "FROM [A].[B] WHERE [Name] = @p1"
    assert parameters == {"p1": name}


def test_names_count_from_one_in_the_order_the_values_appear() -> None:
    first, second = 1, 2
    inner = t"[Z] = {second}"
    text, parameters = compile_statement(t"FROM [A].[B] WHERE [X] = {first} AND {inner}", None)
    assert text == "FROM [A].[B] WHERE [X] = @p1 AND [Z] = @p2"
    assert parameters == {"p1": 1, "p2": 2}


def test_generated_names_skip_every_name_the_text_already_uses() -> None:
    first, second = 1, 2
    inner = t"[Z] = @p2 AND [W] = {second}"
    text, parameters = compile_statement(t"FROM [A].[B] WHERE [X] = @p1 AND [Y] = {first} AND {inner}", None)
    assert text == "FROM [A].[B] WHERE [X] = @p1 AND [Y] = @p3 AND [Z] = @p2 AND [W] = @p4"
    assert parameters == {"p3": 1, "p4": 2}


@pytest.mark.parametrize(
    ("make", "expected"),
    [
        pytest.param(lambda x: t"WHERE [N] = '@p1' AND [Id] = {x}", "WHERE [N] = '@p1' AND [Id] = @p1", id="a string"),
        pytest.param(lambda x: t"WHERE -- @p1\r[Id] = {x}", "WHERE -- @p1\r[Id] = @p1", id="a line comment"),
        pytest.param(
            lambda x: t"WHERE /* @p1 /* @p2 */ @p3 */ [Id] = {x}",
            "WHERE /* @p1 /* @p2 */ @p3 */ [Id] = @p1",
            id="a nested block comment",
        ),
        pytest.param(lambda x: t"WHERE [a@p1] = {x}", "WHERE [a@p1] = @p1", id="a name"),
        pytest.param(
            lambda x: t"WHERE [X] = @p1_x AND [Id] = {x}", "WHERE [X] = @p1_x AND [Id] = @p1", id="a longer name"
        ),
        pytest.param(
            lambda x: t"WHERE [X] = @p1\u00e9 AND [Id] = {x}",
            "WHERE [X] = @p1\u00e9 AND [Id] = @p2",
            id="a parameter a letter beyond ASCII ends",
        ),
        pytest.param(
            lambda x: t"WHERE [X] = @P1 AND [Id] = {x}", "WHERE [X] = @P1 AND [Id] = @p1", id="a name in another case"
        ),
    ],
)
def test_the_numbering_skips_only_the_parameters_the_lexer_reads(
    make: Callable[[int], Template], expected: str
) -> None:
    """A `@p1` inside a string, a comment or a name is no parameter, so the numbering starts from `@p1` past it; a
    parameter's name is its ASCII letters, digits and `_`, as the lexer reads it, and names differ by case."""
    text, parameters = compile_statement(make(7), None)
    assert text == expected
    assert parameters == {expected.rsplit("@", 1)[1]: 7}


def test_a_template_combines_with_named_parameters_of_its_own() -> None:
    value = 1
    text, parameters = compile_statement(
        t"FROM [A].[B] WHERE [X] = @p1 AND [Y] = {value} AND [Z] = @limit",
        {
            "p1": "own",
            "limit": 10,
            "p2": "unused",
        },
    )
    assert text == "FROM [A].[B] WHERE [X] = @p1 AND [Y] = @p3 AND [Z] = @limit"
    assert parameters == {"p1": "own", "limit": 10, "p2": "unused", "p3": 1}


def test_each_interpolation_binds_its_own_parameter() -> None:
    value = 3
    text, parameters = compile_statement(t"{value} {value}", None)
    assert text == "@p1 @p2"
    assert parameters == {"p1": 3, "p2": 3}


@pytest.mark.parametrize("make", [lambda v: t"{v!r}", lambda v: t"{v:>10}"])
def test_conversions_and_format_specs_are_refused(make: Callable[[int], Template]) -> None:
    with pytest.raises(ValueError, match="binds a value"):
        compile_statement(make(1), None)


def test_a_template_takes_its_named_parameters_as_a_mapping() -> None:
    value = 1
    with pytest.raises(TypeError, match="mapping"):
        compile_statement(t"{value}", [("x", 1)])  # type: ignore[arg-type]


@pytest.mark.parametrize(
    ("make", "place"),
    [
        pytest.param(lambda v: t"FROM [A].[B] WHERE [Name] = '{v}'", "quoted string", id="string"),
        pytest.param(lambda v: t"FROM [A].[B] WHERE [Name] = 'it''s {v}'", "quoted string", id="string-after-quote"),
        pytest.param(lambda v: t"FROM [A].[{v}]", "bracketed name", id="bracket"),
        pytest.param(lambda v: t"FROM [A].[B] -- {v}\n", "comment", id="line-comment"),
        pytest.param(lambda v: t"FROM [A].[B] /* /* */ {v} */", "comment", id="nested-block-comment"),
    ],
)
def test_a_value_where_no_parameter_can_stand_is_refused(make: Callable[[int], Template], place: str) -> None:
    with pytest.raises(ValueError, match=f"inside a {place}"):
        compile_statement(make(1), None)


@pytest.mark.parametrize(
    "name",
    [
        pytest.param("[O'Brien]", id="an apostrophe inside a name"),
        pytest.param("[it''s]", id="a doubled apostrophe inside a name"),
        pytest.param("[a]]b]", id="a doubled closing bracket inside a name"),
        pytest.param("[a]]']", id="a doubled closing bracket before an apostrophe"),
        pytest.param("[x[y]", id="an opening bracket inside a name"),
        pytest.param("[x[y]]z]", id="both brackets inside a name"),
        pytest.param("[a;b--c/*d*/]", id="punctuation and comment openers inside a name"),
    ],
)
def test_a_name_ends_at_the_first_closing_bracket_no_other_follows(name: str) -> None:
    """Inside a name every character stands for itself but `]`, so no `'` or `[` there hides the parameter after it."""
    statement = Template(f"FROM [A].{name} WHERE [X] = ", Interpolation(1, "value"))
    text, parameters = compile_statement(statement, None)
    assert text == f"FROM [A].{name} WHERE [X] = @p1"
    assert parameters == {"p1": 1}


@pytest.mark.parametrize(
    "make",
    [lambda v: t"FROM [x[{v}]", lambda v: t"FROM [a'{v}']", lambda v: t"FROM [a]]{v}]"],
    ids=["after an opening bracket", "after an apostrophe", "after a doubled closing bracket"],
)
def test_a_value_inside_a_name_holding_brackets_or_apostrophes_is_refused(make: Callable[[int], Template]) -> None:
    with pytest.raises(ValueError, match="inside a bracketed name"):
        compile_statement(make(1), None)


def test_values_inside_array_literals_are_parameters() -> None:
    first, second, inner = "a", "b", 3
    text, parameters = compile_statement(
        t"UPDATE [A].[B] SET ([Tags]: [{first}, {second}], [Grid]: [[{inner}], []]) WHERE [Id] = 1", None
    )
    assert text == "UPDATE [A].[B] SET ([Tags]: [@p1, @p2], [Grid]: [[@p3], []]) WHERE [Id] = 1"
    assert parameters == {"p1": "a", "p2": "b", "p3": 3}


def test_values_of_array_edits_are_parameters() -> None:
    last, first, index = "z", "a", 2
    text, parameters = compile_statement(
        t"UPDATE [A].[B] SET (ALTER [Tags] (APPEND [{last}], INSERT [{first}] AT 0, REPLACE [{last}] AT {index}))",
        None,
    )
    assert text == "UPDATE [A].[B] SET (ALTER [Tags] (APPEND [@p1], INSERT [@p2] AT 0, REPLACE [@p3] AT @p4))"
    assert parameters == {"p1": "z", "p2": "a", "p3": "z", "p4": 2}


def test_a_bracket_after_a_colon_opens_a_name_unless_a_value_begins_after_it() -> None:
    value = 1
    text, _ = compile_statement(t"UPDATE [A].[B] SET ([Copy]: [Source], [Next]: ([1st])) WHERE [X] = {value}", None)
    assert text == "UPDATE [A].[B] SET ([Copy]: [Source], [Next]: ([1st])) WHERE [X] = @p1"
    with pytest.raises(ValueError, match="inside a bracketed name"):
        compile_statement(t"UPDATE [A].[B] SET ([Copy]: [\u00a0{value}])", None)


def test_a_value_touching_a_joined_template_is_refused() -> None:
    value = 1
    joined = t"AND [X] = 1"
    with pytest.raises(ValueError, match="touching a name"):
        compile_statement(t"FROM [A].[B] WHERE [Y] = {value}{joined}", None)


def test_quotes_brackets_and_comments_that_close_leave_values_bound() -> None:
    value = 1
    statement = t"FROM [A].[B] WHERE [Name] = 'it''s' -- note\nAND [X] = {value} /* a /* b */ */ AND [Y] = {value}"
    text, parameters = compile_statement(statement, None)
    assert text == "FROM [A].[B] WHERE [Name] = 'it''s' -- note\nAND [X] = @p1 /* a /* b */ */ AND [Y] = @p2"
    assert parameters == {"p1": 1, "p2": 1}


@pytest.mark.parametrize("make", [lambda v: t"LIMIT{v}", lambda v: t"{v}AND [X] = 1", lambda v: t"@{v}"])
def test_a_value_touching_a_name_is_refused(make: Callable[[int], Template]) -> None:
    with pytest.raises(ValueError, match="touching a name"):
        compile_statement(make(1), None)


@pytest.mark.parametrize(
    ("statement", "place"),
    [
        (t"FROM [A].[B] WHERE [Name] = 'open", "quoted string"),
        (t"FROM [A].[B", "bracketed name"),
        (t"FROM [A].[B]]", "bracketed name"),
        (t"/* open", "comment"),
    ],
)
def test_a_template_that_ends_inside_a_string_bracket_or_comment_is_refused(statement: Template, place: str) -> None:
    with pytest.raises(ValueError, match=f"ends inside a {place}"):
        compile_statement(statement, None)


def test_a_template_interpolated_into_another_is_joined_to_it() -> None:
    minimum, maximum = 0, decimal.Decimal(1000)
    in_stock = t"[Stock] > {minimum}"
    cheap = t"[Price] < {maximum}"
    text, parameters = compile_statement(t"FROM [Shop].[Products] WHERE {in_stock} AND {cheap} SELECT [Sku]", None)
    assert text == "FROM [Shop].[Products] WHERE [Stock] > @p1 AND [Price] < @p2 SELECT [Sku]"
    assert parameters == {"p1": 0, "p2": maximum}


def test_a_joined_template_is_checked_where_it_stands() -> None:
    inner = t"[X] = 1"
    with pytest.raises(ValueError, match="inside a quoted string"):
        compile_statement(t"FROM [A].[B] WHERE [Name] = '{inner}'", None)
    unclosed = t"[X] = 'open"
    with pytest.raises(ValueError, match="ends inside a quoted string"):
        compile_statement(t"FROM [A].[B] WHERE {unclosed}", None)
