# SPDX-License-Identifier: Apache-2.0
"""The Python client for Mnemic: MQL over Mnemic's wire protocol, synchronous and asynchronous.

```python
import mnemic

with mnemic.connect("tcps://app:secret@db.example.com:5150/shop?fingerprint=9F86...") as db:
    for row in db.query("FROM [Catalog].[Products] WHERE [Price] < @limit", {"limit": Decimal("1000")}):
        print(row["Sku"], row["Price"])
```

`AsyncConnection` is the same API for asyncio. Values bind as parameters, never as text: a t-string statement on
Python 3.14 turns each interpolation into a parameter.
"""

from __future__ import annotations

from mnemic._async import AsyncConnection, AsyncRows, AsyncSubscription, AsyncTransaction
from mnemic._async_pool import AsyncConnectionPool, AsyncLease
from mnemic._client import CancelHandle, Outcome, OutcomeKind, StatementAnswer
from mnemic._groups.again import TransactionOutcome
from mnemic._groups.servers import ServerState
from mnemic._groups.view import ServerInfo
from mnemic._pool import ConnectionPool, Lease, PoolOptions
from mnemic._sync import Connection, Rows, Subscription, Transaction, connect
from mnemic._tls import TlsOptions
from mnemic._transaction import Isolation, RetryPolicy
from mnemic._url import UrlError
from mnemic._version import __version__
from mnemic.errors import (
    BatchError,
    CancellationError,
    ConflictError,
    ConnectionClosedError,
    ConnectionFailedError,
    ConnectionLostError,
    ContractViolationError,
    ErrorClass,
    InterfaceError,
    InternalError,
    MnemicError,
    NoServerError,
    PluginFaultError,
    PoolExhaustedError,
    ProtocolError,
    RequestTimeoutError,
    ResourcePressureError,
    RollbackFailedError,
    ServerError,
    SessionEndedError,
    SessionTerminatedError,
    StructuralCorruptionError,
    TransactionOutcomeUnknownError,
    TransientError,
    TransportError,
    UserError,
    ValidationError,
)
from mnemic.protocol.connect import SessionParameter
from mnemic.protocol.frames import (
    ChangeNotification,
    ChangeType,
    PluginNotification,
    RequestOptions,
    ResultKind,
    SubscriptionKind,
)
from mnemic.protocol.rows import Row
from mnemic.protocol.schema import Field, ResultSchema
from mnemic.types import DateTime, MqlType, PinnedReference, SessionState, TimeOnly, Typed

__all__ = [
    "AsyncConnection",
    "AsyncConnectionPool",
    "AsyncLease",
    "AsyncRows",
    "AsyncSubscription",
    "AsyncTransaction",
    "BatchError",
    "CancelHandle",
    "CancellationError",
    "ChangeNotification",
    "ChangeType",
    "ConflictError",
    "Connection",
    "ConnectionClosedError",
    "ConnectionFailedError",
    "ConnectionLostError",
    "ConnectionPool",
    "ContractViolationError",
    "DateTime",
    "ErrorClass",
    "Field",
    "InterfaceError",
    "InternalError",
    "Isolation",
    "Lease",
    "MnemicError",
    "MqlType",
    "NoServerError",
    "Outcome",
    "OutcomeKind",
    "PinnedReference",
    "PluginFaultError",
    "PluginNotification",
    "PoolExhaustedError",
    "PoolOptions",
    "ProtocolError",
    "RequestOptions",
    "RequestTimeoutError",
    "ResourcePressureError",
    "ResultKind",
    "ResultSchema",
    "RetryPolicy",
    "RollbackFailedError",
    "Row",
    "Rows",
    "ServerError",
    "ServerInfo",
    "ServerState",
    "SessionEndedError",
    "SessionParameter",
    "SessionState",
    "SessionTerminatedError",
    "StatementAnswer",
    "StructuralCorruptionError",
    "Subscription",
    "SubscriptionKind",
    "TimeOnly",
    "TlsOptions",
    "Transaction",
    "TransactionOutcome",
    "TransactionOutcomeUnknownError",
    "TransientError",
    "TransportError",
    "Typed",
    "UrlError",
    "UserError",
    "ValidationError",
    "__version__",
    "connect",
]
