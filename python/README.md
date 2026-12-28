# mnemic

The Python client for [Mnemic](https://mnemic.io): it sends MQL to a Mnemic server over Mnemic's wire protocol from CPython 3.11 or later, from blocking code or from asyncio, and reads the answers as exact Python values. It has no dependencies.

```shell
pip install mnemic
```

The OpenTelemetry API is optional: `pip install "mnemic[otel]"` installs it as well, and the client then reports spans and metrics.

```python
from decimal import Decimal

import mnemic

with mnemic.connect("tcps://app:app-password@db.example.com:5150/shop") as shop:
    shop.execute(
        "INSERT INTO [Shop].[Products] ([Sku]: @sku, [Name]: @name, [Price]: @price, [Stock]: @stock)",
        {"sku": "HOM-3001", "name": "Pour-over coffee set", "price": Decimal(540), "stock": 8},
    )
    for product in shop.query(
        "FROM [Shop].[Products] WHERE [Price] < @limit ORDER BY [Name]",
        {"limit": Decimal(3000)},
    ):
        print(f"{product['Sku']}: {product['Name']}, {product['Price']}")
```

The [Python guide](https://github.com/mnemic/docs/blob/main/Clients/Python/README.md) in the Mnemic manual covers connecting, queries, reading rows into types of the application's own ([your own types](https://github.com/mnemic/docs/blob/main/Clients/Python/types.md)), values, transactions and batches, temporal collections, the pools, [several servers](https://github.com/mnemic/docs/blob/main/Clients/Python/several-servers.md) that hold the same data, cancellation, subscriptions, telemetry and the protocol core, and `mnemic-codegen`, which comes with the client and can write the same types from a database's catalog ([code generation](https://github.com/mnemic/docs/blob/main/Clients/Python/codegen.md)).

The source is in [mnemic/clients](https://github.com/mnemic/clients), under the Apache License 2.0.
