# A listed page

The list links this page after `codegen.md`, whose closing section the test runs last, so the database is still at its first level here:

```python
import os

import mnemic

with mnemic.connect(os.environ["MNEMIC_URL"]) as shop:
    print("listed at schema level", shop.schema_level)
```

It prints:

```text
listed at schema level 1
```
