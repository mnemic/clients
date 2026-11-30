# Adds

```python
import pathlib

runs = pathlib.Path("runs.txt")
runs.write_text((runs.read_text() if runs.exists() else "") + "run\n")
print("added")
```

It prints:

```text
added
```
