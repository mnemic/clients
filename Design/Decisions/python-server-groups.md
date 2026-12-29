# The Python client and several servers

## Context

A Mnemic server may belong to a [server group](../../spec/Clients/server-groups.md): several servers that hold the same data, of which one takes writes. The manual states what a client does with them, and the kit plays it: the traces of `group-rules.json` for the rules, the scenarios of `groups.json` for a whole client. The [Python client](python-client.md) brings forces of its own. It has two pools, one over threads and blocking sockets, one over an event loop, which must decide alike. Its blocking connections are read only by whoever waits for an answer, so nobody hears what an idle one is told. An event loop, a thread and a process may each stop where the program does not expect it: a task is cancelled, a `KeyboardInterrupt` arrives, a pool is collected without being closed, a process forks. And nothing may change for a program on a single server.

## Decision

### The existing pools follow a group

`ConnectionPool` and `AsyncConnectionPool` work with one server and with several, by keyword arguments beside those they had. Whether a server has a group is known only once it answers, and a program should not change when its server gets one. On a server that tells of no group nothing runs beside the pool: no watch, no timer but the eviction, and every call behaves as it did.

`query` is a declared read by the pool's `reads`, since that is what it is for. `execute`, `transaction`, `run_transaction`, `batch`, `subscribe` and a lease go to the server that takes writes unless the call itself says otherwise. The client never reads a statement's text to decide: a server refuses a declared read that writes, before it runs, so an `INSERT` with `RETURNING` through a reading pool fails clearly and nothing is written.

### Three layers, of which only the last knows threads or tasks

- **The rules**, `mnemic._groups.rules`, are a machine without I/O, clock, thread or randomness, as the protocol core is. An event goes in with its time, decisions come out, and one function works the whole state out again after each event, so no order of events reaches a state another order would not. The traces and random worlds of servers are played against it.
- **The fleet**, `mnemic._groups.fleet`, ties the rules to connections of either kind, still without I/O: a bounded place with a queue for each server, the watches, the count of silence, and what is left to do as a list of jobs.
- **The servers** of each pool carry the jobs out. `ServersBase` holds what both do alike, and `Servers` and `AsyncServers` what waits.

`Servers` guards the fleet with one lock, held over no I/O and no other lock. One thread keeps the timers and opens the checks, and each server's watch has a thread that reads it. `AsyncServers` needs no lock: it carries the jobs out right after each event without an `await` between, keeps the timers as one handle of the loop, and has tasks only for openings, so there is nothing to leave behind but what an opening holds.

### The pool does not outlive its holder

The threads and handles hold the servers and never the pool. A finalizer on the pool ends them, so a pool that is collected without `close` leaves no thread, timer, task or connection. The threads are daemons, so none keeps the interpreter alive. A child process begins with no server known, as its pool begins without a connection.

### Silence is counted, not measured

A server that says nothing for the bound is gone. The time is counted in steps of a tenth of the shortest bound, none for more than its length, so a pause of the process, a debugger, a long collection or a laptop that slept is not taken for a silence of the server. While the application leaves its rows unread, nothing is counted, since nobody reads what the server says. A Ping behind other bytes says nothing: it is sent only once the server has confirmed what was written before it, and until then the bytes that leave are the sign of life. Linux tells how many are unconfirmed (`TIOCOUTQ`). macOS and Windows have no documented way that Python knows, and the event loop on Windows shows a write as waiting until all of it is gone. So there the send buffer of a connection whose silence is counted is bound to 128 KiB, and asyncio is given a long write in pieces of 64 KiB (`mnemic._sockets.show_sending`). On a line with a long way such a connection carries no more than 128 KiB in each round trip. The socket of a server found silent is dropped at once, since a close waits for bytes nobody takes.

Once another server takes the writes over, the one before is asked at once, on its watch and on every connection in use, and has the short bound to answer. A Ping that waits already keeps its place, and waits no longer than that from now on. Bytes that arrive before its Pong begin its time anew, as they do for any Ping.

### What is sent again, and what never is

One table, `mnemic._groups.repeats`, says for each kind of work and each way an attempt ends what follows, and both pools ask it at one place. A `COMMIT` nobody answered is settled with `SHOW TRANSACTION OUTCOME`. Its `AGE` is the longer of what the monotonic clock and the wall clock say, since the first may stand still while the machine sleeps and the second may be set back.

- A cancelled task and a `KeyboardInterrupt` during a `COMMIT` or its settling raise `TransactionOutcomeUnknownError`, caused by the interruption, since the interruption alone would say that nothing happened.
- What runs a transaction function again is the conventions' [retrying transactions](../../spec/Clients/conventions.md#retrying-transactions), in a group as on a single server. An error of a second pool or database that the function lets out decides by its class too. The attempt was rolled back before, so running it again writes nothing twice, and nothing runs again after a `COMMIT` of the function's own.
- Whether a statement runs inside a transaction is told by what the session held when it was sent, not by the object it was sent on. A write on a transaction's handle after the function's own `COMMIT` stands alone, so it names a transaction of its own, and its position counts.
- A `COMMIT` the application wrote as text is told by its first word, in either case. One without an answer runs nothing again, and leaves the position of what it wrote unknown.
- A position told with an error, or before an answer broke off, raises what the pool knows and says nothing of the write in doubt, so the write still counts as one of unknown position (`Fleet.answered`).
- A statement inside a transaction, whoever runs it, is one of unknown position when its answer is lost, in doubt or left by its caller and its first word is not among those known to be safe, since it may have committed beside the transaction (`PendingAnswer.outlasts`).
- A write whose rows are collected unread counts as one of unknown position. The finalizer may run anywhere, so it appends to a deque, which the next read empties.
- The rules count the attempts of a call and hold its next one back from the servers it failed on (`servers.Attempts`, `GroupRules.next_attempt`), so a pool sleeps nowhere for a change of the servers: the call waits for a server as any other does, and takes one that fits as soon as there is one. Only the pause after a conflict is slept, since that is the application's `RetryPolicy`. Both end when the pool closes.
- `RetryPolicy.attempts` counts the attempts that met a conflict or a lack of resources. A change of the servers has a time instead, the `select_timeout` from the first attempt it ended. A policy of one attempt runs nothing again. A class that only the application's own policy names counts as a conflict, since nothing says that another server would answer otherwise.
- A call that found no server after an attempt failed raises `NoServerError` with that attempt's failure as its `__cause__`. One whose time ran out while a server fitted raises the failure itself, since a server was not what it lacked. So does one whose pause ended just before its time did, unless it had begun to open a connection by then, which is what failed last.
- A blocking function is given up by the `CancelHandle` its statements take, and gets no parameter of its own. An asyncio one is given up by cancelling its task.
- A question about a transaction ends at once when the pool closes, by closing the connection that carries it, for which `close` would otherwise wait. The call fails with `TransactionOutcomeUnknownError`, the transaction's id and the closed pool as its cause, since the end of the pool alone would hide a `COMMIT` that may have taken effect. The question of an application ends the same way. Asked of a pool that was closed before, it raises the `InterfaceError` of any call.
- An attempt of which nothing was written counts as none, and has the time of the attempt before it. After the first in a row there is no pause, and they grow from the second, since a server may end each session as it begins.
- A batch is one attempt of one statement in the table, until one of its statements may commit by itself. What that one committed outlives the session, so the batch is `Work.BATCH` then, and is sent again only when not even its `BEGIN` was written. The client goes by the first words the manual names as safe (`mnemic._transaction.may_commit_itself`), since no list of the others stays complete. The lease notes that the `BEGIN` was answered, because the last request alone does not say it: a `COMMIT` refused on a connection that had ended was never sent. The pool hears how each statement of such a batch ended, so the position one reached counts, and a lost one is a write of unknown position. The batch's error does not say that nothing was committed.
- What follows a batch is decided by the statement it failed at. The ones behind it are cancelled by the client, which says nothing. `ConnectionPool.batch` keeps the statements an iterator gives, which would have none left for the next attempt.
- `transaction_outcome` asks again until the settling time ends when its answer is lost or the server refuses for now. Whatever error ends the question that runs then, that of its own cancellation too, it fails with `TransactionOutcomeUnknownError`, the id it was asked about and the class `CANCELLATION`: the class of the refusal would look like one to run the transaction again for. A question that never found a server fails with the `NoServerError` of any call.
- No method of the pool takes a function and gives it a connection without a transaction. A block on `connection()` is the application's own and never runs again. So the kit's scenario of such a function that runs twice is left out, and the one that runs once is played on a lease.

### What is measured

The four `mnemic.client.*` metrics of the conventions' [telemetry](../../spec/Clients/conventions.md#telemetry) are recorded by the pool (`mnemic._telemetry.PoolInstrumentation`), with one server too. The wait for a server ends when the rules last named one (`Ticket.fitted_at`), so neither the pool's own queue nor the opening is in it. A question about a transaction waits for a server as any call that writes does, and is measured so. An unknown outcome is counted once, where the call of the pool ends with it: a statement, rows, a batch, `run_transaction` and a `transaction()` block. What runs on a lease is the application's own, and a question that stays unanswered is about a transaction counted before. A call whose time ran out while a server fitted raises its last attempt's failure, and makes no second operation of it.

### A cancelled opening closes its socket

`loop.create_connection` races the addresses of a name in tasks. When it is cancelled just after one connected, the socket is left in a local variable of the race and stays open until it is collected. The client closes the sockets it finds in the frames of that cancellation's traceback. A pool that ends its openings as a matter of course cannot leave that to the collector.

## Consequences

- `max_size` bounds the connections to one server, so a pool of a group of three may hold three times as many, and a watch for each.
- The blocking pool runs one thread for the timers and one for each watch once its server tells of a group.
- A statement may be sent twice when the first sending certainly did nothing, never when it may have done something. That one raises `TransactionOutcomeUnknownError`.
- Three limits may end a waiting call, each with its own error: `NoServerError` for the wait for a server, `PoolExhaustedError` behind the pool's own full place, `RequestTimeoutError` for the call's own `timeout`.
- A change to the rules is one change for both pools, and each scenario of the kit runs through both.

## Rejected alternatives

- **A pool class of its own for several servers.** Rejected because a program would then have to know what its server is before it connects.
- **The asyncio servers written alone, or the blocking ones on a hidden event loop.** Rejected because the two would come to differ, and a hidden loop deadlocks or needs a thread for every blocking call. The parts that decide are shared instead, and only waiting is written twice.
- **A task for each watch and for the timers.** Rejected because a forsaken task is destroyed pending with a complaint on the loop, where a handle just goes.
- **A race of addresses of the client's own under asyncio.** Rejected because `create_connection` follows RFC 8305 and other loops bring their own. Only what its cancellation leaves is mended.
- **Bounding what the system holds unsent, with `TCP_NOTSENT_LOWAT`.** Rejected because it changes how every large statement is sent, for a question that is asked only of a silent connection. Asking how many bytes are unconfirmed also tells of the last megabytes, which the system takes at once with the Ping behind them. On macOS a write does not heed the option.
- **Reading a statement's first word to tell reads from writes.** Rejected because a query may write through a function or `RETURNING`, and the server knows.

## Implementation

- `mnemic._groups` — the rules (`rules.GroupRules`, `servers`, `repeats`, `position`), the fleet (`fleet.Fleet`), the attempts of one call (`again.Repeats`, `again.Ending`, `again.Question`), the settings (`settings.GroupSettings`) and the view (`view.ServerInfo`).
- `mnemic._servers.ServersBase`, `mnemic._sync_servers.Servers`, `mnemic._async_servers.AsyncServers` — what carries it out; `mnemic._client.Observer` — what a connection tells them; `mnemic._sockets.unconfirmed` — the bytes the server has not confirmed.
- `mnemic.NoServerError`, `mnemic.ServerInfo`, `mnemic.ServerState`, `mnemic.TransactionOutcome` — what a program sees.
- `tests/kit/test_group_rules_kit.py`, `tests/kit/test_groups_kit.py`, `tests/unit/test_group_rules.py`, `tests/unit/test_server_groups.py`, `tests/unit/test_server_groups_faults.py`, `tests/unit/test_server_groups_telemetry.py` — the traces, the scenarios, the random worlds, and what neither shows.

## References

- D. Schinazi and T. Pauly, RFC 8305, *Happy Eyeballs Version 2: Better Connectivity Using Concurrency*, 2017. <https://www.rfc-editor.org/rfc/rfc8305>
- Python documentation, *asyncio: Event loop, opening network connections*. <https://docs.python.org/3/library/asyncio-eventloop.html#opening-network-connections>
- Python documentation, *weakref: finalizer objects*. <https://docs.python.org/3/library/weakref.html#finalizer-objects>
- Linux man-pages, *tcp(7)*, `SIOCOUTQ`: the unsent and unconfirmed bytes of a socket's send queue. <https://man7.org/linux/man-pages/man7/tcp.7.html>
