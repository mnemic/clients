# A guide whose program connects to a URL written into it

A reader's `MNEMIC_URL` would never reach the program, so it fails the page:

```python
import mnemic

with mnemic.connect("tcps://app:app-password@db.example.com:5150/shop") as shop:
    print(shop.ping())
```

It prints:

```text
<n>
```

## Pages
