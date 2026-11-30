# A guide whose page cuts a version's validity

## The examples' collections

```python
import os

import mnemic

with mnemic.connect(os.environ["MNEMIC_URL"]) as shop:
    shop.execute("BEGIN MIGRATION 0")
    shop.execute(
        "CREATE COLLECTION [Shop].[Rates] (Temporal: TRUE) WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Rate] INT32 NOT NULL)"
    )
    shop.execute("COMMIT MIGRATION")
    shop.execute("INSERT INTO [Shop].[Rates] (([Id]: 1, [Rate]: 5) VALID FROM '2026-01-01T00:00:00Z')")
    print("created")
```

It prints:

```text
created
```

So the program runs once. Run again, it fails with [`SCHEMA_LEVEL_MISMATCH`](../../MqlReference/errors.md#schema_level_mismatch) and changes nothing.

## Pages

- [Cuts](cuts.md): a page whose program calls off a scheduled rate and leaves the current one ending in 2099.
