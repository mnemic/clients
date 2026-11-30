# A guide whose database holds more than the sample

The README makes the fixtures' sample database and one more collection, so the catalog it made differs from the one the sample database's script makes.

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
await db.execute('CREATE COLLECTION [Fixture].[Extra] WITH SCHEMA ([Id] INT32 PRIMARY KEY)');
await db.execute('CREATE INDEX ON [Fixture].[Items] ([Name])');
await db.execute('CREATE COLLECTION [Fixture].[Rates] (Temporal: TRUE) WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Rate] INT32 NOT NULL)'); await db.execute('COMMIT MIGRATION'); await db.execute("INSERT INTO [Fixture].[Rates] (([Id]: 1, [Rate]: 5) VALID FROM '2026-01-01T00:00:00Z')");
await db.execute("INSERT INTO [Fixture].[Items] ([Id]: 1, [Name]: 'one')");
console.log('made');
```

It prints:

```text
made
```

## Pages
