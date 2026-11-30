# A guide whose page migrates the database

## The examples' collections

```python
import os

import mnemic

with mnemic.connect(os.environ["MNEMIC_URL"]) as shop:
    shop.execute("BEGIN MIGRATION 0")
    shop.execute("CREATE COLLECTION [Shop].[Products] WITH SCHEMA ([Sku] STRING PRIMARY KEY)")
    shop.execute("COMMIT MIGRATION")
    print("created")
```

It prints:

```text
created
```

So the program runs once. Run again, it fails with [`SCHEMA_LEVEL_MISMATCH`](../../MqlReference/errors.md#schema_level_mismatch) and changes nothing.

## Pages

- [Listed](listed.md): a page other than the code generation page that migrates.
