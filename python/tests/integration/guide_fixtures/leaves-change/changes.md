# Changes

```python
import os

import mnemic

with mnemic.connect(os.environ["MNEMIC_URL"]) as shop:
    shop.execute("INSERT INTO [Shop].[Products] ([Sku]: 'CMP-1101') ON CONFLICT DO NOTHING")
    print("added")
```

It prints:

```text
added
```
