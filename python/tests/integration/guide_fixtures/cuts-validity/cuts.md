# Cuts

Its program schedules a rate for 2099 and calls it off without giving the rate before it back its open end, so the current rate now ends in 2099:

```python
import os

import mnemic

with mnemic.connect(os.environ["MNEMIC_URL"]) as shop:
    shop.execute("UPDATE [Shop].[Rates] SET ([Rate]: 6) WHERE [Id] = 1 VALID FROM '2099-01-01T00:00:00Z'")
    shop.execute("CANCEL VERSION AT '2099-01-01T00:00:00Z' FROM [Shop].[Rates] WHERE [Id] = 1")
    print("called off, the rate ending in 2099")
```

It prints:

```text
called off, the rate ending in 2099
```
