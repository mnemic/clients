# Listed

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
