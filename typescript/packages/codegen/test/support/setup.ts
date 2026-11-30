// SPDX-License-Identifier: Apache-2.0
// The catalog the golden file comes from, every client's: the conformance kit's setup, then enums, named types and subtypes, as
// python/tests/support/codegen.py builds it, and the rows the generated decoders read; and, apart from it, collections the
// recording does not hold.
import { readFileSync } from 'node:fs';

const kit = JSON.parse(readFileSync(new URL('../../../../../spec/Protocol/Conformance/results.json', import.meta.url), 'utf8')) as {
  setup: string[];
};

/** The kit's setup runs migrations from level 0, so the migration after them is numbered by how many it runs. */
const nextLevel = kit.setup.filter((statement) => statement.startsWith('BEGIN MIGRATION')).length;

/** The statements that build the recorded catalog on a fresh database. */
export const GOLDEN_SETUP: readonly string[] = [
  ...kit.setup,
  `BEGIN MIGRATION ${String(nextLevel)}`,
  "CREATE ENUM [Billing].[Status] (INT32) VALUES (1 = 'Pending', 2 = 'Paid', 3 = 'It''s refunded')",
  "CREATE ENUM [Big] (INT64) VALUES (9007199254740993 = 'Huge', -1 = 'Minus')",
  "CREATE ENUM [Billing].[Kind] (GUID) VALUES ('550e8400-e29b-41d4-a716-446655440000' = 'Card', '6ba7b810-9dad-11d1-80b4-00c04fd430c8' = 'Invoice')",
  'CREATE TYPE [Billing].[Money] AS ([Amount] DECIMAL NOT NULL, [Currency] STRING NOT NULL) WITH CHECK ([Amount] >= 0)',
  'CREATE TYPE [Billing].[Priced] EXTENDS [Billing].[Money] AS ([Sku] STRING, [Kind] [Billing].[Kind])',
  [
    'CREATE COLLECTION [Billing].[Invoices] WITH SCHEMA (',
    '[Id] GUID PRIMARY KEY, [Status] [Billing].[Status] NOT NULL, [Statuses] ARRAY [Billing].[Status], [Big] [Big],',
    '[Total] [Billing].[Money] NOT NULL, [Lines] ARRAY [Billing].[Priced], [Grid] ARRAY ARRAY OBJECT ([X] INT32 NOT NULL),',
    '[Part] OBJECT ([Power] INT32) WITH SUBTYPE [solar] ([Efficiency] DECIMAL) WITH SUBTYPE [wind] ([Blades] INT32),',
    '[Parts] ARRAY OBJECT ([Power] INT32) WITH SUBTYPE [battery] ([Capacity] INT32 NOT NULL),',
    "[Doubled] INT64 AS ([Big] * 2), [Note] STRING DEFAULT 'none', [Pins] ARRAY INT64 PINNED REFERENCES [Kit].[Customers],",
    '[Customer] INT64 REFERENCES [Kit].[Customers], [Embedding] VECTOR(4), [Day] DATEONLY, [At] TIMEONLY, [Flag] BOOL NOT NULL DEFAULT FALSE)',
  ].join(' '),
  'CREATE COLLECTION [Billing].[Payments] WITH SCHEMA ([Id] INT64 PRIMARY KEY, [Amount] [Billing].[Money] NOT NULL) WITH SUBTYPE [card] ([Last4] STRING NOT NULL) WITH SUBTYPE [invoice] ([DueDays] INT32 NOT NULL, [Kind] [Billing].[Kind])',
  'CREATE COLLECTION [Odd Names].[Line items] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [unit price] DECIMAL, [2nd] STRING)',
  'COMMIT MIGRATION',
];

/** Rows for the generated decoders to read: the kit's setup writes the rest. */
export const GOLDEN_ROWS: readonly string[] = [
  [
    "INSERT INTO [Billing].[Invoices] ([Id]: '0193f2a1-7b5c-7d13-8e2a-91b7c4d05f13', [Status]: 2, [Statuses]: [1, 3],",
    "[Big]: 9007199254740993, [Total]: ([Amount]: 12.50, [Currency]: 'SEK'),",
    "[Lines]: [([Amount]: 2, [Currency]: 'SEK', [Sku]: 'A-1', [Kind]: '550e8400-e29b-41d4-a716-446655440000')],",
    '[Grid]: [[([X]: 1)], []], [Part]: SUBTYPE [wind] ([Power]: 5, [Blades]: 3),',
    '[Parts]: [SUBTYPE [battery] ([Power]: 1, [Capacity]: 100)], [Pins]: [PIN(7, 1)], [Customer]: 7,',
    "[Embedding]: VECTOR[1, 2, 3, 4], [Day]: '2024-02-29', [At]: '12:34:56.7890123')",
  ].join(' '),
  "INSERT INTO [Billing].[Invoices] ([Id]: '0193f2a1-7b5c-7d14-8e2a-91b7c4d05f13', [Status]: 1, [Total]: ([Amount]: 0, [Currency]: 'EUR'))",
  "INSERT INTO [Billing].[Payments] SUBTYPE [card] ([Id]: 1, [Amount]: ([Amount]: 5, [Currency]: 'SEK'), [Last4]: '4242')",
  "INSERT INTO [Billing].[Payments] SUBTYPE [invoice] ([Id]: 2, [Amount]: ([Amount]: 9, [Currency]: 'SEK'), [DueDays]: 30, [Kind]: '6ba7b810-9dad-11d1-80b4-00c04fd430c8')",
  "INSERT INTO [Odd Names].[Line items] ([Id]: 1, [unit price]: 1.5, [2nd]: 'b')",
];

/**
 * Collections the recorded catalog does not hold, on a database of their own, and a row of each: an enum and a collection whose
 * names hold a `]` the catalog writes doubled, apostrophes and a `[`, which the generator reads back and writes into descriptors a
 * statement takes as they are; and a collection whose subtype's own fields are objects, an array of them and a polymorphic object,
 * whose nested fields the catalog lists under the subtype.
 */
export const SEPARATE_SETUP: readonly string[] = [
  'BEGIN MIGRATION 0',
  "CREATE ENUM [Odd Names].[Grade]]s] (INT32) VALUES (1 = 'A', 2 = 'B')",
  "CREATE COLLECTION [Odd Names].[O'Brien [list]]] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [it's] STRING, [it''s] INT32, [Grade] [Odd Names].[Grade]]s] NOT NULL)",
  [
    'CREATE COLLECTION [Sub].[Vehicles] WITH SCHEMA ([Id] INT32 PRIMARY KEY,',
    '[Part] OBJECT ([Power] INT32) WITH SUBTYPE [solar] ([Eff] OBJECT ([A] INT32, [B] OBJECT ([C] INT32))))',
    'WITH SUBTYPE [car] ([Addr] OBJECT ([City] STRING, [Geo] OBJECT ([Lat] FLOAT64)), [Parts] ARRAY OBJECT ([X] INT32),',
    '[Inner] OBJECT ([K] INT32) WITH SUBTYPE [k1] ([Q] INT32))',
  ].join(' '),
  'COMMIT MIGRATION',
  "INSERT INTO [Odd Names].[O'Brien [list]]] ([Id]: 1, [it's]: 'one', [it''s]: 2, [Grade]: 1)",
  [
    'INSERT INTO [Sub].[Vehicles] SUBTYPE [car] ([Id]: 1, [Part]: SUBTYPE [solar] ([Power]: 1, [Eff]: ([A]: 2, [B]: ([C]: 3))),',
    "[Addr]: ([City]: 'Lund', [Geo]: ([Lat]: 55.7)), [Parts]: [([X]: 4)], [Inner]: SUBTYPE [k1] ([K]: 5, [Q]: 6))",
  ].join(' '),
];
