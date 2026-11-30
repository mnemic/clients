# Counted

```python
import pathlib

runs = pathlib.Path("runs.txt")
lines = runs.read_text().splitlines() if runs.exists() else []
print(len(lines), "runs")
```

It prints:

```text
0 runs
```
