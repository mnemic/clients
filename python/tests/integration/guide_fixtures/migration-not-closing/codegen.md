# Code generation

```python
print("generated")
```

It prints:

```text
generated
```

## After a migration

```python
import os

import mnemic

with mnemic.connect(os.environ["MNEMIC_URL"]) as shop:
    shop.execute("BEGIN MIGRATION 0")
    shop.execute("CREATE COLLECTION [Shop].[Products] WITH SCHEMA ([Sku] STRING PRIMARY KEY)")
    shop.execute("COMMIT MIGRATION")
    print("migrated")
```

It prints:

```text
migrated
```

## A section after it

```python
print("after")
```

It prints:

```text
after
```
