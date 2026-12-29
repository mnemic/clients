# The Java client and several servers

## Context

Several servers can hold the same data as one server group, of which one takes writes at a time. The manual fixes what every client does with them ([several servers](../../spec/Clients/server-groups.md)): which server a call goes to, what is sent again, how a lost `COMMIT` is settled and when a server counts as gone. The kit holds the rules as traces and as scenarios ([conformance](../../spec/Protocol/conformance.md)).

Java adds forces of its own. Every call blocks its thread, many threads share one pool, an interrupt is how a caller gives up, and [the Java client](java-client.md) is one module without runtime dependencies whose pool applications already use. A server that belongs to no group must see what it saw before.

## Decision

### The rules are one part that knows only events

`internal.groups.GroupRules` decides everything the manual's rules decide: the state of each server, who takes writes, what to check and when, which server a call goes to, and what a read is declared with. It is told events with the time in whole milliseconds, and when a write was lost and a statement sent in nanoseconds, since a read may follow a lost write within the millisecond. It gives out decisions. It opens nothing, waits for nothing, reads no clock and holds no lock. An event changes facts only, and one method then derives all the rest from them, so no order of events needs a case of its own. Every trace of the kit plays against it directly, and random worlds of a million steps hold it to what must never happen. What is sent again is one table, `SentAgain`, checked against every row of the kit's.

### One pool, whether one server or many

`ConnectionPool` stays the application's face and finds a group by itself, from the addresses given and from what one server tells of the others. `ServerConnections` runs the rules for it: a bounded pool of connections for each server, at most two of them being opened at once, and a watch on each server once one told of its group. A connection belongs to the server that answered on it, not to the address it was opened at.

With one address whose server tells of no group everything is as it was: a caller opens the connection it needs on its own thread and gets that connection's failure as it is, no timer runs, nothing watches and nothing is sent again.

### One lock, which nothing waits under

A `ReentrantLock` guards the rules and all that the pools count, so an event and what follows from it are one step for every other thread. What takes time never runs under it: opening, checking, a Ping and closing run on virtual threads, and what the rules decide starts such a thread or wakes a caller. The lock is taken before a connection's own and never after it. A connection therefore tells of a report and of its end without holding its lock, on the thread that read it, and before it hands over the answers that came with the report.

An answer's position is noted in a queue without a lock, since answers come far more often than calls choose, and the rules read the queue before they are asked anything.

### Threads that end with the pool

Every thread a pool starts is a virtual one that the pool knows. `close` interrupts those that open, check or wait, lets those that close connections finish, and waits for all of them, so no connection, timer or thread outlives it. The one timer runs only while the rules have something to do at a known time.

### Work is sent again by the pool, never by a connection

`PoolCall` is one call of the application: where each attempt goes, which servers failed it, how much of its time is left, and whether another attempt follows, which only the table says. It reads what became of a request from the request itself, not from the exception, since two ends the table tells apart can reach the application as one type. `query` waits for the first row before it returns, because from then on nothing is sent again, and rows read before a failure are handed over before it.

What ended an attempt decides how the next one is bounded, and `GroupRules.ended` keeps that account. Attempts that met a conflict or a lack of resources are counted, and the caller's thread sleeps between them. Attempts that met a change, a server that went away or lost the right to take writes, share one time and no number, since a change of the server that takes writes can need any number of them. Their pause is not slept: it only keeps the servers the call failed on from being chosen until it is over, so a call goes to another server that fits at once, and the end of the time, a cancellation and the closing of the pool end the pause with the wait. When the time is over the call fails with what ended its last attempt, or with the lack of a server and that failure as its cause.

A server may accept each session and end it at once. An attempt of which nothing was written counts for nothing, and from the second in a row the server pauses for the call in the same way.

The work of a transaction function may fail by its own while every statement it sent on this pool succeeded, for instance by an error of a second database. As with one server, the attempt is rolled back first and the class of that failure decides. It says nothing about the server, which stays the first choice for the next attempt. After a `COMMIT` the work sent itself nothing runs again. The application's `RetryPolicy` sets the number of attempts after a conflict and the waits between them, and the classes it leaves out end the work whatever the table says. A policy of one attempt means that the work never runs twice, so a change ends it too.

A `ROLLBACK` lost with its connection is no failure of its own, with one server as with several: the end of the session rolls the transaction back. One the server answered with an error stops everything, since the session may still hold the transaction, and a batch notes it on its exception. A batch is sent again after something of it was written only when `Batches` knows each of its statements, by the first word, as one that the end of the session takes back: no list of those that commit by themselves (`COMMIT`, `GRANT`, a plugin's) stays complete.

A write whose position nobody knows is noted at the connection, whoever sent it: a statement of the pool, of a lease or of a function, a `COMMIT` sent as text, and rows the caller stopped reading. A lost statement inside a transaction is none, unless it may commit beside it, as each may whose first word is not known to be safe, or a `COMMIT` or `ROLLBACK` was still on its way when it was sent, since it may have run behind it. So the next declared read is current also when the application never told the pool of the loss.

### What a server is asked, and what is ended for it

When a server tells with a higher epoch that it takes the writes, the one before has two seconds to show a sign of life, on its watch and on each connection that awaits an answer, so calls that hang on a server that stood still end early. A Ping that already waits is not sent twice. Its wait takes the shorter time from then on (`WireConnection.hurry`).

The pool ends what it is opening at a server that stopped fitting, by an interrupt of the virtual thread that opens it. The opening leaves its place and its turn at once, and how it ends says nothing any more, neither about the server, which may be well again by then, nor to a call. A caller's own thread is never interrupted: it opens only while one server is all there is.

### An interrupt during a COMMIT leaves its outcome in doubt

An interrupt cancels the `COMMIT`, whose answer decides. Without one in time the outcome is unknown, and the pool does not go on to ask: the thread was told to stop. The exception is `TransactionOutcomeUnknownException`, never `CancelledException`, which would say that nothing happened, and the flag stays set. A Kotlin coroutine's cancellation is an interrupt of the call's thread, so it ends the same way.

### Time by two clocks

Every timer runs by `System.nanoTime`, which no clock change moves. On some systems it stands still while the machine sleeps, and a transaction's age must never be told too short. So the age of a transaction is the longer of the time by `System.nanoTime` and by the wall clock.

A process that stood still, for a debugger or a busy machine, finds its timers due before its threads have read what arrived meanwhile. So a server's silence after a Ping is counted in ten steps (`Silence`). A step counts for no more than its length, and one that took more than twice as long counts for nothing, so the reader runs before the connection is judged. A Ping waits behind the statement being sent, so its time begins once it was written, and until then what leaves is a sign of life. What the system's own socket buffer still holds, nobody sees, and Linux takes up to 4 MB into it. So once a pool follows several servers it asks the system to hold no more than 128 KiB for each connection (`SO_SNDBUF`), which Linux doubles. Java offers no `TCP_NOTSENT_LOWAT`, which would bound only what was not sent yet. The price is that a long statement over a distant link goes out at no more than that amount for each round trip.

### Trust is per server

A server's certificate is checked for the host of the address it is reached at. Where the application trusts by fingerprint, the one the group tells for a server is trusted beside those given, for that server alone. Where authorities decide, a told fingerprint is nothing. The user and the password of the URL go to every server of the group and over the URL's scheme alone.

### A single connection chooses once

`Mnemic.connect` opens the one address of its URL as before. When that server says it is one of several and does not fit what the URL asks for, or when the URL names several addresses, it chooses as one call of a pool does, keeps that connection and closes the rest. Nothing on it, or on a lease, goes to another server or is sent again.

## Consequences

- A pool of several servers holds up to `maxSize` connections to each, and one more to watch it.
- A pool that follows a group keeps virtual threads and one timer between two calls. One that does not keeps what it kept before.
- An application's calls run on its own threads. A thread that waits for a server waits on a condition, which holds no platform thread when it is a virtual one.
- `execute` stays on the server that takes writes whatever the pool's `reads` say, since its text is not read to find out whether it writes. An application names the reads that may go elsewhere by `query` or by the call's own options.
- What a pool measures of its choices names no server. It goes to `Instrumentation.startServerGroup`, a default method that returns nothing, so an implementation written for 1.0 still compiles and measures what it did.
- `pool::acquire` stays an exact method reference, because the lease for reads has a name of its own, `acquireRead`.

## Rejected alternatives

- **A second pool class for several servers.** An application would have to know beforehand what its servers are, and would change its code to add a second one.
- **An actor**, one thread that owns the rules and takes events from a queue. Every acquire would then cost two hand-overs between threads, also for one server, where the lock costs nothing when nobody else wants it.
- **`synchronized`.** Before Java 24 a virtual thread that waits in it holds its platform thread.
- **Sending a statement again from what its exception says.** `ConnectionException` alone does not tell a request the server never started from one whose answer was lost.
- **Retrying inside a transaction the application began by hand, or on a lease.** What such work did before is known to the application alone.
- **Asking what became of a `COMMIT` after an interrupt**, for a last short time. A thread that was told to stop would stay, and the answer might still not come.

## Implementation

- `ConnectionPool`: the public calls. `PoolCall`: the attempts of one call and the question about a lost `COMMIT`. `Transactions`: the attempts of a transaction function.
- `ServerConnections`: the rules at work, with the pools, the watches, the timer, the callback and closing. `SingleConnection`: `Mnemic.connect`.
- `internal.groups`: `GroupRules` with `GroupServer`, `GroupCall`, `Failure`, `GroupTimers`, `Position` and `SentAgain`.
- `WireConnection` tells its listener of reports, its end and positions. `Silence` counts how long a server sent nothing. `ServerReport` reads what a server tells of its group.
- `GroupRulesKitTest` and `GroupScenariosTest`: the kit's traces and scenarios. The two scenarios with a `function` are left out, since this client gives an application no function without a transaction that a pool would run again. `GroupWorldTest`: the random worlds. `SeveralServersTest`: a full pool, leases, batches, interrupts, telemetry, passwords and closing. `SeveralServersLossTest`: lost writes, openings the pool ends, slow sending, an address that leads elsewhere, and calls that wait while the pool closes. `SilenceTest`: when a server counts as silent.

## References

- [Several servers](../../spec/Clients/server-groups.md) and [the server group protocol](../../spec/Protocol/server-groups.md).
- [The Java client](java-client.md).
- JEP 444, *Virtual Threads*. <https://openjdk.org/jeps/444>
- JEP 491, *Synchronize Virtual Threads without Pinning*. <https://openjdk.org/jeps/491>
- Java SE 21 API, `System.nanoTime`: a time source unrelated to any other notion of system or wall-clock time. <https://docs.oracle.com/en/java/javase/21/docs/api/java.base/java/lang/System.html#nanoTime()>
- Michael Mitzenmacher, *The Power of Two Choices in Randomized Load Balancing*, IEEE Transactions on Parallel and Distributed Systems 12(10), 2001. <https://doi.org/10.1109/71.963420>
