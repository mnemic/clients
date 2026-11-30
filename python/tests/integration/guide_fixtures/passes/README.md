# A guide that uses every mechanism

The guide test writes each titled block into the project folder, runs each program and command with `MNEMIC_URL` set, and compares what it printed on standard output, never on standard error, with the output block after it, where `<n>` stands for a number and a line of `...` for any number of lines. A fence's words after its language, such as `generated`, are read and ignored.

```toml title="pyproject.toml" generated
[project]
name = "fixture"
```

## The examples' collections

The README's first connection creates the guide's database, and its collections come first. A section whose program runs a migration never runs twice on one database. Its program runs again right after it ran, and must then fail as the section says:

```python
import os

import mnemic

with mnemic.connect(os.environ["MNEMIC_URL"]) as shop:
    shop.execute("BEGIN MIGRATION 0")
    shop.execute("CREATE COLLECTION [Shop].[Products] WITH SCHEMA ([Sku] STRING PRIMARY KEY)")
    shop.execute("COMMIT MIGRATION")
    print("created")
```

It prints:

```text
created
```

So the program runs once. Run again, it fails with [`SCHEMA_LEVEL_MISMATCH`](../../MqlReference/errors.md#schema_level_mismatch) and changes nothing.

## A first program

A titled program is written, and the run command after it runs it:

```python title="app.py"
import os
import pathlib
import sys

print("a warning, which the output block does not show", file=sys.stderr)
print(pathlib.Path("pyproject.toml").read_text(encoding="utf-8").splitlines()[1])
url = os.environ["MNEMIC_URL"]
print(f"MNEMIC_URL: tcps {url.startswith('tcps://sa:')}, fingerprint {'?fingerprint=' in url}   ")
print("length", len(url))
print("a line the block leaves out")
print("another")
print("done")
```

```bash
python app.py
```

```powershell
python app.py
```

It prints:

```text
name = "fixture"
MNEMIC_URL: tcps True, fingerprint True
length <n>
...
done
```

A program may write a URL the client refuses before any socket opens, since it only parses it:

```python
import mnemic

try:
    mnemic.connect("tcps://db.example.com:5150/shop?fingerprint=12")
except mnemic.UrlError as error:
    print(error.rule)
```

It prints:

```text
fingerprint
```

The generator runs with the test's `MNEMIC_URL`, and without the `MNEMIC_URL` and `MNEMIC_TLS_FINGERPRINT` of the test's own environment:

```shell
mnemic-codegen --out shop_models.py --collection "[Shop].[Products]"
```

It prints:

```text
Wrote shop_models.py.
```

## Credentials and certificates

A line that sets a variable sets it for the programs after it, the quickstart's user and password standing for the test server's:

```bash
export GUIDE_USER=sa
export GUIDE_PASSWORD=change-this-local-password
```

```powershell
$env:GUIDE_USER = "sa"
$env:GUIDE_PASSWORD = "change-this-local-password"
```

```python
import os
import urllib.parse

import mnemic

url, _, fingerprint = os.environ["MNEMIC_URL"].partition("?fingerprint=")
password = urllib.parse.unquote(urllib.parse.urlsplit(url).password or "")
print("the server's password:", os.environ["GUIDE_PASSWORD"] == password)
tls = mnemic.TlsOptions(fingerprint=fingerprint)
user = os.environ["GUIDE_USER"]
with mnemic.connect(url, tls=tls, user=user, password=os.environ["GUIDE_PASSWORD"]) as shop:
    print("signed in at schema level", shop.schema_level)
```

It prints:

```text
the server's password: True
signed in at schema level 1
```

## Shown and not run

A command the test cannot run is shown and never run:

```bash no-run
docker exec -it mnemic mnemic-shell
```

A statement shown, never run:

```sql
FROM [Shop].[Products] SELECT [Sku]
```

## Pages

- [Code generation](codegen.md): a page whose closing section migrates the database, which the test runs last.
- [Listed](listed.md): a page the list links, which runs too, before that closing section.
