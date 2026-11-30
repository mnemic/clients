# Writes

It sets a variable for the programs after it, which the database never holds:

```bash
export SHOP_NOTE=third
```

```python
import os

print(f"noted {os.environ['SHOP_NOTE']}")
```

It prints:

```text
noted third
```
