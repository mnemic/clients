# A guide whose page migrates the database before its closing section

The guide test makes the project in an empty folder with the install block's commands, writes a titled block into it, runs the program with `MNEMIC_URL` set and compares what it printed on standard output, never on standard error, with the output block, where `<n>` stands for a number and a line of `...` for any number of lines. A fence's words after its language, such as `generated`, are read.

## Install

```shell
npm install @mnemic/client
```

```shell
npm init -y
npm pkg set type=module
npm install @mnemic/client
npm install --save-dev @mnemic/codegen
```

## A first program

The program reads `MNEMIC_URL` alone, and its database is shown as `shop`. It makes the fixtures' sample database, whose catalog the guide test compares with the one the sample's own script makes:

```ts title="app.ts"
import { readFileSync } from 'node:fs';
import { connect } from '@mnemic/client';

console.error('a warning, which the output block does not show');
const manifest = JSON.parse(readFileSync('package.json', 'utf8')) as { type: string };
console.log(`type: ${manifest.type}`);
const url = process.env['MNEMIC_URL'] ?? '';
console.log(`MNEMIC_URL: tcps ${String(url.startsWith('tcps://sa:'))}, fingerprint ${String(url.includes('?fingerprint='))}   `);
await using db = await connect(url);
console.log(`database: ${db.database}, length ${url.length}`);
await db.execute('BEGIN MIGRATION 0');
await db.execute("CREATE ENUM [Fixture].[Size] (INT32) VALUES (1 = 'Small', 2 = 'Large')");
await db.execute('CREATE COLLECTION [Fixture].[Items] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Name] STRING NOT NULL)');
await db.execute('CREATE INDEX ON [Fixture].[Items] ([Name])');
await db.execute('CREATE COLLECTION [Fixture].[Rates] (Temporal: TRUE) WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Rate] INT32 NOT NULL)'); await db.execute('COMMIT MIGRATION'); await db.execute("INSERT INTO [Fixture].[Rates] (([Id]: 1, [Rate]: 5) VALID FROM '2026-01-01T00:00:00Z')");
await db.execute("INSERT INTO [Fixture].[Items] ([Id]: 1, [Name]: 'one')");
console.log('a line the block leaves out');
console.log('done');
```

```shell
node app.ts
```

It prints:

```text
type: module
MNEMIC_URL: tcps true, fingerprint true
database: shop, length <n>
...
done
```

The generator runs on the same `MNEMIC_URL`, and what it prints is compared too:

```shell
npx mnemic-codegen \
  --out src/db.ts \
  --collection '[Fixture].[Items]'
```

It prints:

```text
Wrote src/db.ts.
```

A statement shown, never run:

```sql
FROM [Shop].[Products] SELECT [Sku]
```

## Pages

- [Migrates](migrates.md): a page whose first section migrates the database, which only the closing section may.
