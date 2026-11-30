# Cuts

Its program schedules a rate for 2099 and calls it off without giving the rate before it back its open end, so the current rate now ends in 2099:

```ts
import { connect } from '@mnemic/client';

await using db = await connect(process.env['MNEMIC_URL'] ?? '');
await db.execute(`UPDATE [Fixture].[Rates]
SET ([Rate]: 6)
WHERE [Id] = 1
VALID FROM '2099-01-01T00:00:00Z'`);
await db.execute(`CANCEL VERSION AT '2099-01-01T00:00:00Z' FROM [Fixture].[Rates]
WHERE [Id] = 1`);
console.log('called off, the rate ending in 2099');
```

It prints:

```text
called off, the rate ending in 2099
```
