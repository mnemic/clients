# Changes

Its program renames the README's item and leaves it renamed:

```ts
import { connect } from '@mnemic/client';

await using db = await connect(process.env['MNEMIC_URL'] ?? '');
await db.execute("UPDATE [Fixture].[Items] SET ([Name]: 'renamed') WHERE [Id] = 1");
console.log('renamed');
```

It prints:

```text
renamed
```
