# A guide whose README makes a collection the sample database lacks

## The examples' collections

```python
import os

import mnemic

with mnemic.connect(os.environ["MNEMIC_URL"]) as shop:
    shop.execute("BEGIN MIGRATION 0")
    shop.execute("CREATE COLLECTION [Shop].[Products] WITH SCHEMA ([Sku] STRING PRIMARY KEY, [Name] STRING NOT NULL)")
    shop.execute("CREATE COLLECTION [Shop].[Extra] WITH SCHEMA ([Id] INT32 PRIMARY KEY)")
    shop.execute("COMMIT MIGRATION")
    shop.execute("INSERT INTO [Shop].[Products] (([Sku]: 'ELE-2001', [Name]: 'Aurora headphones'))")
    print("created")
```

It prints:

```text
created
```

So the program runs once. Run again, it fails with [`SCHEMA_LEVEL_MISMATCH`](../../MqlReference/errors.md#schema_level_mismatch) and changes nothing.

## Pages
- [Listed](listed.md): a page the list links, which never runs, since the README fails first.
