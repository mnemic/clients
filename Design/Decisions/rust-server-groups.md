# The Rust client and several servers

## Context

A server group is several servers that hold the same data, of which one takes writes. [Several servers](../../spec/Clients/server-groups.md) says how every client works with one: which server a call goes to, when a server is asked again, what is sent again, and what becomes of a `COMMIT` whose answer is lost. The conformance kit plays those rules as traces, events in and decisions out, and as scenarios against scripted servers ([conformance](../../spec/Protocol/conformance.md)).

The Rust client has two APIs, one async on tokio and one blocking without a runtime, over one core without I/O ([the Rust client](rust-client.md)). An async Rust call is a future its caller may drop wherever it waits, so a call can end at any `await` without running another line. A server group adds work that runs beside the calls: a watched connection to each server, timers, and settling what was lost.

## Decision

### The rules are a state machine without I/O

`mnemic/src/groups/` holds the rules: `rules.rs` the events, the timers and what follows from them, `servers.rs` what is known of each server, `choosing.rs` which one a call goes to, and `sent_again.rs` what a failure allows. They are one `struct` that takes events with the time they happened and gives decisions, such as to check a server, to close its idle connections or to refuse a call. The traces of the kit and random worlds play them without a socket or a clock.

### One hub carries them out for both APIs

`groups/hub.rs` holds the rules, a pool for each server, the watches and the calls that wait, under one mutex. `groups/work.rs` holds what sends a call again and settles a lost `COMMIT`. Both are written once, as async functions generic over a `Transport`. The transport of the blocking API waits inside its futures, so each is ready at its first poll, and that API needs no runtime and no second copy of the logic.

- **Nothing waits under a lock.** A decision that closes, wakes, opens or pings is noted under the hub's lock and carried out after it. Locks are taken in one order: a session's, that of its connection's place in the rules, the hub's. The code under the hub's lock is generic over the connection, so it cannot reach into one.
- **An answer reaches the rules before its caller.** A session tells the hub while it is locked, so no caller holds an answer whose position or report the rules have not read.
- **One task or thread for each pool, the keeper, runs the timers.** A panic ends one round of it, and it starts again, so the watches never fall silent. It and every opening hold the pool weakly, so the last handle of the pool ends them.

### A dropped future leaves nothing behind

What a call holds is held by a guard: its place in the rules, its ticket in a full pool, a connection being opened, a lease, a question about a transaction. The guard gives it back when the future is dropped. A statement that was written and is given up is cancelled, and it counts as a write that may have happened unless it was a declared read, so the pool's next declared read asks for current data. So does a `COMMIT` whose future is dropped after it was written, also when its failure had arrived and nobody had read it.

A connection whose reading or writing task ends before the connection does, by a panic or because its runtime was shut down, counts as lost, so no call waits for an answer that cannot come.

### What ended an attempt says how its call goes on

`sent_again.rs` turns each failure into one of three words: *again* after a conflict, *changed* when the server changed or went away, and *uncounted* when nothing was written. The rules keep a count and a time for each (`Attempts` in `choosing.rs`), so that five attempts bound conflicts and 15 s bound a change, and the traces play both. `work.rs` knows neither number.

- **An opening the pool ends itself is no failure.** A server that turns `Suspect` has the openings to it ended, and what comes of one afterwards, an error or a connection, counts neither for its call nor for the server. An error that arrived in that moment would otherwise fail a call whose server was `Up` again before the call went on.
- **A `ROLLBACK` lost with its connection is a fact of the connection, and one answered with an error is a fact of the server.** Only the second stops a transaction function. A batch keeps it beside its own failure, since it reports one `BatchError`, and is not sent again then. Neither is one whose caller stopped a statement of it by its timeout, whatever answered that statement: a batch keeps the record a transaction keeps.
- **A row that is handed out ends the question of whose failure it is.** `query` returns at the first row, so what breaks off later is the application's to see. The rows hold their lease through a small trait, by which the pool still hears of an outcome nobody knows.

### Silence is measured in steps, from the moment the Ping leaves

A connection of a group that owes an answer for 10 s asks with a Ping whether its server is there, and is given up when nothing arrives for 5 s after it. Three things that are no silence of the server do not count:

- **The way of the Ping.** It waits behind the statement being written. Until it left, bytes that leave are a sign of life. The async API writes in pieces of 64 KiB, so that a long statement shows them.
- **A pause of the process.** The 5 s are counted in ten steps, and a step counts for no more than its length however late it is, so a process that stood still reads what arrived meanwhile before it decides. The last step ends with a look of 0.1 s, which comes again when it is late. Without it a pause shorter than a step, at the end, closed a connection whose answer waited in the socket, since the timers may run before the reader.
- **Bytes the system took and has not sent.** A socket takes megabytes at once. From the moment a connection counts its server's silence, it has the system take 128 KiB. On Linux and Android these are bytes not yet sent (`TCP_NOTSENT_LOWAT`), through `socket2`, which the client already depends on, with its feature `all` and from version 0.6.5. On macOS, Windows and the others they are the send buffer (`SO_SNDBUF`). A connection to a server without a group, or one with `direct`, is left to the system.

### What the shared text leaves open

- **`query` follows the reads in force, `execute` only its own statement's.** `execute` is what a program writes with, so a pool's `Config::with_reads` never turns it into a declared read. `Statement::with_reads` does.
- **`acquire_read` takes the `Reads`.** A pool whose queries go to the server that takes writes can so lease one that only reads.
- **The moment a write was lost is kept exactly**, not in the rules' milliseconds. A read on a connection that is there already leaves within the same millisecond, and its current answer ends the doubt only when it was sent after.
- **A batch is sent again by what its statements are known not to do.** Once anything of it was written, it is sent again only when each of its statements begins with a word of a short list, the ones that take effect with their transaction alone. A list of the others, `COMMIT`, `ROLLBACK`, `GRANT` and what a plugin adds, never ends, and a word missing there would save a write twice. A word missing on the short list costs an attempt. By the same list a statement that may commit beside the open transaction counts as a write, in a batch, a transaction function or a transaction begun by hand: when its answer is lost or in doubt, the next declared read asks for current data. So does a statement sent before the `BEGIN` in front of it is answered, which commits alone where the server refuses that `BEGIN`. In a batch it does so too when the answer tells no position.
- **Rows that arrived before a connection ended** are handed out before the failure, on a single server too. When the statement is a write of unknown outcome, that failure says so, however the rows are read.
- **No function is given a connection without a transaction.** The rules say when a client that offers one runs it again. In this client, statements that commit one by one run on the pool, on a lease or as a batch, and a function that is to run again takes `transaction`. The kit's two scenarios of such a function are therefore not played.
- **A caller that waits in the blocking API has a time to give.** It cannot drop a future, so `TransactionOptions::with_timeout` bounds the attempts, the pauses and the waits of `transaction` together, in both APIs. A statement that runs when the time ends is cancelled as by a timeout of its own. A `COMMIT` is never cut short, since nobody would know then what became of it, and a lost one is settled in its own time.
- **The wait for a server is measured only where there is one to choose**, so a pool with one server in no group reports what it did before.
- **A `COMMIT` whose outcome is being asked about when the pool closes** ends at once and fails as one of unknown outcome, whose text says that the pool was closed. "The pool is closed" alone would hide a transaction that may have committed. So does a call of `transaction_outcome` that had begun.

### Errors

`Error::NoServer` holds why no server was found, what was known of each and, as its `source()`, what ended the call's last attempt, and `Error::TransactionOutcomeUnknown` the transaction. No text of an error or of `Debug` shows a password, and a refused URL is quoted nowhere, since a password that was not percent-encoded reads as a host, a port or a parameter.

## Consequences

- An application moves from one server to a group by its URL alone, in either API.
- A pool for a group holds one more connection to each server, its watch. The blocking API has a reading thread for it, as for every connection.
- On macOS and Windows a connection to a server group sends at most 128 KiB for each round trip, about 1.3 MB/s over a line of 100 ms, since the send buffer also holds what is on its way. macOS has `TCP_NOTSENT_LOWAT` too, but a write there does not heed it, as the Go client measured.
- A write whose future is dropped has no error to say that its outcome is unknown. `Statement::with_timeout` ends a statement with one.
- Each opening, wait and timer exists once, so a fault mended there is mended in both APIs. The price is the generic `Transport`, which a reader has to know first.

## Rejected alternatives

- **A copy of the pool for each API**, as the pool for one server was written. The rules for a group have many more places where a call can end, and two copies would differ in some of them.
- **The blocking API on a runtime of its own.** It would bring tokio to programs that chose the blocking API to be without it.
- **An actor**: one task that owns the state and is sent messages. A dropped future would have to send its last message without waiting, and the blocking API would need a thread switch for each lease. A mutex held for microseconds needs neither.
- **A task for each watch.** Its Pings are the session's own question whether its server is there, so an open watch needs no task.
- **More attempts, or longer pauses, to outlast a takeover.** A number says nothing about time: five attempts are over in 0.3 s, and enough of them to wait 15 s would go on as long under conflicts.
- **Subscribing again after a takeover.** What changed in between is not known, and only the application can read it.

## Implementation

- `mnemic/src/groups/scenarios.rs` plays the kit's scenarios in both APIs against scripted servers, `traces.rs` its traces, and `world.rs` random worlds. The scenario of a process that stands still runs in a process of its own, which is stopped and goes on, on Unix.
- `groups/drops.rs` drops a call at every place it waits, both when it begins to wait and when it was woken and has not run. After each drop the pool is at rest, the next call gets its place, no server saw a statement inside a transaction left open, and a declared read shows a write that may have happened.
- `groups/faults.rs` holds what no trace and no scenario shows, such as an address that leads to another server, a long statement on a slow line, a panic in the keeper, an opening the pool ends while its answer arrives, and what the pool tells its telemetry.

## References

- Cory Benfield, *Writing I/O-Free (Sans-I/O) Protocol Implementations*. <https://sans-io.readthedocs.io/>
- Tokio, *Cancellation and `select!`*. <https://docs.rs/tokio/latest/tokio/macro.select.html#cancellation-safety>
- Linux manual pages, *tcp(7)*, `TCP_NOTSENT_LOWAT`. <https://man7.org/linux/man-pages/man7/tcp.7.html>
- Marc Brooker, *Exponential Backoff And Jitter*, full jitter. <https://aws.amazon.com/blogs/architecture/exponential-backoff-and-jitter/>
