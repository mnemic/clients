# SPDX-License-Identifier: Apache-2.0
"""The catalog the code generator's golden files come from: the conformance kit's setup, then enums, named types,
subtypes and odd names. Every client's generator is tested on this same catalog."""

from __future__ import annotations

import json
import pathlib
from typing import Any, Final

from support.kit import load

DATA: Final = pathlib.Path(__file__).resolve().parent.parent / "data"
GOLDEN: Final = pathlib.Path(__file__).resolve().parent.parent / "golden"
FIXTURE: Final = DATA / "codegen_catalog.json"
"""The catalog `GOLDEN_SETUP` builds, with the server version and database set to `normalized`'s."""
GOLDEN_MODULE: Final = GOLDEN / "catalog.py"
"""What the generator writes from `FIXTURE`."""

_KIT_SETUP: Final[list[str]] = load("results.json")["setup"]
_NEXT_LEVEL: Final = 1 + max(
    int(statement.split()[2]) for statement in _KIT_SETUP if statement.startswith("BEGIN MIGRATION ")
)
"""The schema level the golden migration begins: the one after the kit's last."""

GOLDEN_SETUP: Final[tuple[str, ...]] = (
    *_KIT_SETUP,
    f"BEGIN MIGRATION {_NEXT_LEVEL}",
    "CREATE ENUM [Billing].[Status] (INT32) VALUES (1 = 'Pending', 2 = 'Paid', 3 = 'It''s refunded')",
    "CREATE ENUM [Big] (INT64) VALUES (9007199254740993 = 'Huge', -1 = 'Minus')",
    "CREATE ENUM [Billing].[Kind] (GUID) VALUES ('550e8400-e29b-41d4-a716-446655440000' = 'Card', "
    "'6ba7b810-9dad-11d1-80b4-00c04fd430c8' = 'Invoice')",
    "CREATE TYPE [Billing].[Money] AS ([Amount] DECIMAL NOT NULL, [Currency] STRING NOT NULL) "
    "WITH CHECK ([Amount] >= 0)",
    "CREATE TYPE [Billing].[Priced] EXTENDS [Billing].[Money] AS ([Sku] STRING, [Kind] [Billing].[Kind])",
    " ".join(
        (
            "CREATE COLLECTION [Billing].[Invoices] WITH SCHEMA (",
            "[Id] GUID PRIMARY KEY, [Status] [Billing].[Status] NOT NULL, [Statuses] ARRAY [Billing].[Status],",
            "[Big] [Big], [Total] [Billing].[Money] NOT NULL, [Lines] ARRAY [Billing].[Priced],",
            "[Grid] ARRAY ARRAY OBJECT ([X] INT32 NOT NULL),",
            "[Part] OBJECT ([Power] INT32) WITH SUBTYPE [solar] ([Efficiency] DECIMAL)",
            "WITH SUBTYPE [wind] ([Blades] INT32),",
            "[Parts] ARRAY OBJECT ([Power] INT32) WITH SUBTYPE [battery] ([Capacity] INT32 NOT NULL),",
            "[Doubled] INT64 AS ([Big] * 2), [Note] STRING DEFAULT 'none', [Pins] ARRAY INT64 PINNED REFERENCES "
            "[Kit].[Customers],",
            "[Customer] INT64 REFERENCES [Kit].[Customers], [Embedding] VECTOR(4), [Day] DATEONLY, [At] TIMEONLY,",
            "[Flag] BOOL NOT NULL DEFAULT FALSE)",
        )
    ),
    "CREATE COLLECTION [Billing].[Payments] WITH SCHEMA ([Id] INT64 PRIMARY KEY, [Amount] [Billing].[Money] NOT NULL) "
    "WITH SUBTYPE [card] ([Last4] STRING NOT NULL) "
    "WITH SUBTYPE [invoice] ([DueDays] INT32 NOT NULL, [Kind] [Billing].[Kind])",
    "CREATE COLLECTION [Odd Names].[Line items] WITH SCHEMA "
    "([Id] INT32 PRIMARY KEY, [unit price] DECIMAL, [2nd] STRING)",
    "COMMIT MIGRATION",
)
"""The statements that build the golden catalog on a fresh database."""

GOLDEN_ROWS: Final[tuple[str, ...]] = (
    "INSERT INTO [Billing].[Invoices] ([Id]: '0193f2a1-7b5c-7d13-8e2a-91b7c4d05f13', [Status]: 2, [Statuses]: [1, 3], "
    "[Big]: 9007199254740993, [Total]: ([Amount]: 12.50, [Currency]: 'SEK'), "
    "[Lines]: [([Amount]: 2, [Currency]: 'SEK', [Sku]: 'A-1', [Kind]: '550e8400-e29b-41d4-a716-446655440000')], "
    "[Grid]: [[([X]: 1)], []], [Part]: SUBTYPE [wind] ([Power]: 5, [Blades]: 3), "
    "[Parts]: [SUBTYPE [battery] ([Power]: 1, [Capacity]: 100)], [Pins]: [PIN(7, 1)], [Customer]: 7, "
    "[Embedding]: VECTOR[1, 2, 3, 4], [Day]: '2024-02-29', [At]: '12:34:56.7890123')",
    "INSERT INTO [Billing].[Invoices] ([Id]: '0193f2a1-7b5c-7d14-8e2a-91b7c4d05f13', [Status]: 1, "
    "[Total]: ([Amount]: 0, [Currency]: 'EUR'))",
    "INSERT INTO [Billing].[Payments] SUBTYPE [card] "
    "([Id]: 1, [Amount]: ([Amount]: 5, [Currency]: 'SEK'), [Last4]: '4242')",
    "INSERT INTO [Billing].[Payments] SUBTYPE [invoice] ([Id]: 2, [Amount]: ([Amount]: 9, [Currency]: 'SEK'), "
    "[DueDays]: 30, [Kind]: '6ba7b810-9dad-11d1-80b4-00c04fd430c8')",
    "INSERT INTO [Odd Names].[Line items] ([Id]: 1, [unit price]: 1.5, [2nd]: 'b')",
)
"""Rows for the generated models to decode: the kit's setup writes the rest."""


def normalized(catalog: dict[str, Any]) -> dict[str, Any]:
    """The catalog with what differs from one server and run to the next set to what the golden files hold."""
    return {**catalog, "serverVersion": "1.0.0", "database": "golden"}


def fixture() -> dict[str, Any]:
    catalog: dict[str, Any] = json.loads(FIXTURE.read_text(encoding="utf-8"))
    return catalog
