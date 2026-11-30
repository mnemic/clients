# A guide whose example prints something else the second time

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

- [Counted](counted.md): a page whose lead example counts what a later page adds.
- [Adds](adds.md): a page that writes a line to a file of the project, so the count is another when the guide runs again.
