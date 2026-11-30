# A guide whose database lacks the sample's index

The README makes the sample's enum and collection without its secondary index, so the catalog it made differs from the sample's in the index alone, which no collection's description names.

## Install

```shell
npm install @mnemic/client
```

```shell
npm init -y
npm pkg set type=module
npm install @mnemic/client
```

## A first program

```ts
import { connect } from '@mnemic/client';

await using db = await connect(process.env['MNEMIC_URL'] ?? '');
await db.execute('BEGIN MIGRATION 0');
await db.execute("CREATE ENUM [Fixture].[Size] (INT32) VALUES (1 = 'Small', 2 = 'Large')");
await db.execute('CREATE COLLECTION [Fixture].[Items] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Name] STRING NOT NULL)');
await db.execute('CREATE COLLECTION [Fixture].[Rates] (Temporal: TRUE) WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Rate] INT32 NOT NULL)'); await db.execute('COMMIT MIGRATION'); await db.execute("INSERT INTO [Fixture].[Rates] (([Id]: 1, [Rate]: 5) VALID FROM '2026-01-01T00:00:00Z')");
await db.execute("INSERT INTO [Fixture].[Items] ([Id]: 1, [Name]: 'one')");
console.log('made');
```

It prints:

```text
made
```

## Pages
