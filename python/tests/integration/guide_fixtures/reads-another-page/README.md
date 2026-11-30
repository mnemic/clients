# A guide whose page prints what another page set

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

- [Writes](writes.md): a page that sets a variable.
- [Reads](reads.md): a page that shows the variable the page before it set, which a reader who comes to it from the README alone never has.
