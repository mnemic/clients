# A guide whose migration runs a second time without failing

## The examples' collections

```python
import os

import mnemic

with mnemic.connect(os.environ["MNEMIC_URL"]) as shop:
    try:
        shop.execute("BEGIN MIGRATION 0")
        shop.execute("CREATE COLLECTION [Shop].[Products] WITH SCHEMA ([Sku] STRING PRIMARY KEY)")
        shop.execute("COMMIT MIGRATION")
    except mnemic.ServerError:
        pass
    print("created")
```

It prints:

```text
created
```

The page says that a second run fails with [`SCHEMA_LEVEL_MISMATCH`](../../MqlReference/errors.md#schema_level_mismatch), but the program swallows it.

## Pages
