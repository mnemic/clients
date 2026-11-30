# Migrates

Its first section migrates the README's database, which only a page's closing section, the last that holds a program, may:

## A migration

```ts
import { connect } from '@mnemic/client';

await using db = await connect(process.env['MNEMIC_URL'] ?? '');
await db.execute('BEGIN MIGRATION 1');
await db.execute('ALTER COLLECTION [Fixture].[Items] ADD FIELD [Note] STRING');
await db.execute('COMMIT MIGRATION');
console.log('migrated');
```

It prints:

```text
migrated
```

## The closing section

```ts
import { connect } from '@mnemic/client';

await using db = await connect(process.env['MNEMIC_URL'] ?? '');
console.log((await db.query('FROM [Fixture].[Items] SELECT [Name]').all()).length);
```

It prints:

```text
1
```
