# Code generation

```python
print("generated")
```

It prints:

```text
generated
```

## After a migration

The closing section migrates the database, so the test runs it after every other page, and after the second run of them all:

```python
import os

import mnemic

with mnemic.connect(os.environ["MNEMIC_URL"]) as shop:
    shop.execute("BEGIN MIGRATION 1")
    shop.execute("ALTER COLLECTION [Shop].[Products] ADD FIELD [Note] STRING")
    shop.execute("COMMIT MIGRATION")
    print("migrated")
```

It prints:

```text
migrated
```

It runs once: run again, `BEGIN MIGRATION 1` fails with [`SCHEMA_LEVEL_MISMATCH`](../../MqlReference/errors.md#schema_level_mismatch).

A connection opened after the commit reports the new level:

```python
import os

import mnemic

with mnemic.connect(os.environ["MNEMIC_URL"]) as shop:
    print("schema level", shop.schema_level)
```

It prints:

```text
schema level 2
```
