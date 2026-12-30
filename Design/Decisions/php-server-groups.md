# The PHP client and several servers

## Context

Several servers can hold the same data as one server group, of which one takes writes at a time. The manual fixes what every client does with them ([several servers](../../spec/Clients/server-groups.md)): which server a call goes to, what is sent again, how a lost `COMMIT` is settled and when a server counts as gone. The kit holds the rules as traces and as scenarios ([conformance](../../spec/Protocol/conformance.md)).

PHP adds one force of its own. Most PHP has no background work: a request starts, talks to the server and ends within milliseconds, and a worker that lives for days still runs nothing between two requests. A client there keeps no connection that only listens, sends no Ping in between, and learns of a change from its answers and its own questions alone. On the Revolt event loop the same package can do what clients in other languages do.

## Decision

### The rules are one part that knows only events

`Internal\Group\GroupRules` decides everything the manual's rules decide: the state of each server, who takes writes, what to check and when, which server a call goes to, and what a read is declared with. It is told events with the time in whole milliseconds and answers with a list of `Decision`s. It opens nothing, reads no clock and draws no random number: whoever tells it an event gives the time and the draw. So every trace of the kit plays against it directly, and random worlds of a million steps hold it to what must never happen. What is sent again is one table, `SentAgain`, checked against every row of the kit's.

`Internal\Group\Servers` runs the rules for a pool. A decision may set off the next event, so decisions are taken in rounds, and what a connection learns while it reads is told to the rules at once and carried out only when the connection is free again.

### One pool, whether one server or many

`Pool` keeps its methods and finds a group by itself, from the addresses given and from what one server tells of the others. Each server has connections of its own, up to `maxConnections`, and at most two of them are opened at once. One address whose server tells of no group works as before: one Connect, no watch, no timer and nothing sent again.

A caller's timeout covers the choice of a server, the pauses and every repeat once the pool follows a group. With one server alone it bounds the statement, as it always did.

`Connection::connect` chooses a server by the same rules, through a pool of one that hands its connection over and ends. Nothing on a connection or a lease goes to another server or is sent again.

### On an event loop a watch for each server, without one a question when a call waits

The pool asks its waiter which of the two it is. `RevoltWaiter` implements the internal interface `Background`, so timers and readable streams are there: each server has a watch, a server-level connection that no fiber waits for, whose timers and streams are unreferenced and never keep the loop running. Before anything is judged by the time after the loop stood still, what arrived meanwhile is read.

Every other waiter blocks, or is the application's own, and gets no watch. The checks then run inside a call that has no server to go to, and begin one after another. Each opens a connection the call can use, with the database and the session parameters, so a healthy request signs in once to the server it works with and not a second time to look at it. A server that refuses such a session for a reason of its own, such as a database it does not have or no place for another session, is asked again by a server-level connection, since that refusal says nothing about its health. An idle connection that answers a Ping is as good as a new one, because a server pushes what changed before the Pong, so a worker that rested signs in nowhere again.

A call that waits without an event loop reads the idle connections it has every 25 ms, which is how it hears that a server takes writes again. A server to which it has no connection left cannot tell it, so that one is checked again instead, with the usual gap between two checks of a server. Without the two, a call would wait ten seconds for the next check of servers that all said a moment ago that they only read.

### A silent server costs one call a second

A process that was stopped, or a machine that hangs, still has its kernel accept connections, and nobody ever answers on one. Without an event loop such a server once used up the whole time of a call, and every request failed although the others were well. So a check that has run for 1 s stays open, since the server may only be slow, and the next begins beside it. The first answer that serves the call wins, and the checks that still run then close. The same second holds for the connection a call opens to a server that answered a moment ago, which then goes on as that server's check, and for an idle connection that is asked before it is leased.

Opening a connection is therefore a generator, `Connection::opening`: TCP to the addresses of a name, the TLS handshake and the sign-in, each yielding the streams it waits for as a `StreamWait` in place of waiting. One alone runs over the waiter as before. `Internal\Group\Openings` runs several over one `stream_select`, within the calls that wait and never between two calls. Fibers would have hidden the steps, but on PHP 8.3 none can switch in a destructor, where an application may use a pool. `SelectWaiter` waits for all of them at once through the internal interface `SeveralStreams`. Under an application's own waiter, which takes one stream, they are looked at every 20 ms.

What is given up closes at once: an exception thrown into the generator closes whatever it opened. After each round of decisions, every opening that is no server's check any more is closed, so nothing is left open when a call ends, whichever way it ends.

One thing blocks all of them: PHP resolves a host name only by a call that waits for the resolver.

### Nothing about who takes writes outlives the process

A process that begins knows only its addresses. It asks the first of them, and that server names the one that takes writes. So a request costs one sign-in when the first address is the right one, and two otherwise.

What a process does leave for the next is an order: which of the addresses given to ask first. It is the one of the server that served its first call. When no server answered in the time of a call, it is the next address the process did not come to ask. Without this, each request would find out again that the first server is gone or silent, and with it one request does.

`ServerMemory` is the interface, `Internal\Group\ApcuMemory` its use of the APCu extension, which is on by default where PHP has it on, since it needs no setup and costs microseconds. An application gives its own cache instead, or `false`. What comes out of a cache is not trusted: a value that is none of the addresses given is passed over, so whoever can write to it can change the order and never where a password goes. For the same reason an address that only a server told is never remembered. The key is a hash of the addresses, the scheme and the `reads` of the pool, and holds neither the user nor the password. On an event loop every address is asked at once, so there is no order to remember.

### Trust is per server

A server's certificate is checked for the host of the address it is reached at, or for the one name the application set. Where the application trusts by fingerprint, `TlsTrust` adds the one the group tells for a server to those given, for that server alone. Where authorities decide, a told fingerprint is nothing. A server whose certificate is not trusted is `Refused` and not merely down. PHP tells of a certificate refused in the handshake by its message alone, so `Failures::untrusted` reads it there, and the exception stays the `ConnectionFailedException` it is with one server.

### Errors

`NoServerException` is the one new public exception. It carries the manual's code, whether a retry may help, the time waited, and what the client knew of each server as `ServerInfo`. The text of a server's failure is a few words of the client's own or the server's error code, never the server's message, which may hold a value.

`TransactionOutcomeUnknownException` keeps its class and now also reports any statement whose answer says that its outcome is in doubt. `transactionOutcome` throws it too when the answer to its question stays lost until `settleTimeout` ends, with the id that was asked about.

A connection whose call waits for a silent server is closed after a Ping without a Pong. Two things are no silence.

- **A process that stood still.** The time for the Pong is counted in ten steps, and a step counts for no more than its length however late it ends. A watch compares the number of its reads with what it was as the step before ended, since a loop that goes on reads everything in the moment after that. A call reads what is there before it counts, and each read begins its count anew.
- **A statement that takes long to send,** behind which the Ping waits. Until the Ping has left, each byte that leaves begins the silence anew. On Linux the system may take megabytes at once, so a Ping that has left the client may still wait there. PHP cannot ask how much that is. It has seen how fast the rest of the statement went, and gives the Pong twice the time that what the system took at first needs at that speed, at most 30 s more. A statement the system took whole gives no such measure and gets no more time.

When another server takes over, the one before is asked at once, on its watch and on each connection that awaits an answer, with 2 s for a sign of life. A Ping that waits already gets that time from then on. A normal question ends with the first byte that arrives. This one ends only with its Pong, and each byte begins the 2 s anew, since rows that were on their way when the server froze say nothing of it.

A write is noted as lost when its caller stops waiting for it, not only when its answer ends: rows of a write that are closed early, dropped or cancelled may still be on their way when the next read goes out. A statement in a transaction is not noted, since its `COMMIT` is, unless it may commit by itself: the `COMMIT`, and any other whose first word is not known to be safe, but for a `ROLLBACK`. One sent behind such a statement without an answer is noted too, since it may have ended the transaction, as a `ROLLBACK` does. So is one sent while the session holds nothing by the answers read, whatever else it still has to answer: another fiber's write on the same lease, or the rows of a query. What such a write names for its outcome is stricter: it names a transaction of its own only when nothing awaits an answer.

The application's own question about a transaction waits for a server that takes writes until the time to settle ends, which is longer than a call waits, and then ends as unknown, whatever the last answer was. So it asks the server to wait no longer than the time that is left.

A pool measures how long calls wait for a server, how often they move, how often another server takes the writes and how many outcomes stay unknown. None of these names a server, since a group's servers come and go and each address would be a series of its own. An unknown outcome counts once for each call, also when rows break off that the application was reading.

`GroupRules::attemptEnded` keeps what the attempts of a call came to: five for conflicts, the time for choosing a server for a row of them whose server changed or went away. `Attempts` sleeps only after a conflict. After any other end the next call asks at once, and the rules hold the pause against the servers the work failed on, so it goes on in the moment another server takes over. When the time is over, the call throws what failed last, or a `NoServerException` with that as its previous exception. A batch whose `ROLLBACK` was answered with an error is not sent again, as no function is.

A batch is one transaction to the client, yet a statement of it may commit by itself: a `COMMIT` of its own, or one that commits beside an open transaction, as `GRANT` or a plugin's statement. Sent again whole, it would be saved twice. So a batch whose `BEGIN` was written is sent again only when each of its statements begins with a word the end of a session takes back (`SentAgain::maySave`). The words that are safe are listed, not those that are not, since no list of the others stays complete. `BatchProgress` tells how far an attempt came. The statement that failed first decides, also when the session ended and one behind it could not be sent any more.

A process that forks, as a command with `pcntl_fork` does, gives its child a copy of each connection over the same socket. Used by both, it would mix two sessions' bytes, and a goodbye or a `ROLLBACK` from a destructor in the child would end what the parent has under way. So a `Socket` knows the process that opened it. In any other, the connection is lost before anything is read or written, and the pool opens another one. What the pool knows of its servers holds in the child too, and so does the position of what was written before. The end of a TLS session is out of the client's hands: PHP ends the session of each stream it frees, and frees all of them as a process ends, which ends the parent's. The child keeps those streams until then, and the guide says to make a pool after the fork.

A wait before another attempt ends when the pool closes, and the call then says that it is closed. Of a `COMMIT` in doubt that would hide what may have taken effect, so the call, or the application's own question, fails with `TransactionOutcomeUnknownException`, the id and the closed pool in its text. From the second attempt in a row of which nothing was written, that server has a pause too, longer each time, since it may end every session as it begins.

A transaction function runs again for an error of a retryable class it throws itself, whoever answered with it, as the [retry rule](../../spec/Clients/conventions.md#retrying-transactions) says. The transaction was rolled back, so no write of it happens twice. The end of another connection, or an unknown commit elsewhere, runs nothing again.

## Consequences

- A PHP process without an event loop finds out that a server is gone by failing on it. The call that does so goes on to another server when the table allows it, and waits for one within `selectTimeout`.
- Where nothing is remembered, every request begins at the first address given. A server there that takes the connection and never answers, or a host that swallows packets, costs each request 1 s, and one request where something is remembered. A pool that lives on pays it once, and again for each server that freezes later. While a server that many clients sign in to at once takes longer than 1 s to answer, a request signs in to another one too.
- A blocking `Pool` of several servers holds up to `maxConnections` to each.
- An application that brings its own `Waiter` gets the behaviour without a loop, even when it runs fibers, since `Waiter` has no way to watch a stream beside a call.
- A callback in `onServersChanged` runs on the loop as things change. Without a loop it runs as a call of the pool ends.

## Rejected alternatives

- **New methods on `Waiter`** for timers and streams. It is a public interface that applications implement, and each new method would break them.
- **A watch without an event loop**, read at the start of each call. It would cost a second connection to every server for a process that may live for 50 ms, and nobody would answer its Pings between two calls.
- **A shorter time for a check without an event loop**, after which it fails. A server that many clients sign in to at once is slow, and one given up early only gets another sign-in at the end of its queue.
- **All addresses at once without an event loop**, as on one. Every request would sign in to every server, and a sign-in is deliberately slow.
- **A check as a connection of its own without an event loop**, as the watch is on one. Each request would sign in twice to the server it works with, and a sign-in is deliberately slow.
- **Persistent sockets between requests** (`STREAM_CLIENT_PERSISTENT`). A later request could not know what session its connection holds, and PHP gives the socket to whatever asks for the same address.
- **Remembering between requests which server takes writes.** The knowledge is wrong exactly when it matters, after another server took over, and a write sent by it is refused or, worse, waits.
- **A class of its own for a pool of several servers.** An application would have to know beforehand what its servers are, and would change its code to add a second one.

## Implementation

- `Pool`: the public calls, and the repeats of a statement and a batch. `Internal\TransactionRunner::follow` repeats a transaction function.
- `Internal\Group\GroupRules` with `Knowledge`, `KnownServer`, `Choosing`, `OwnWrites`, `SentAgain` and `Timers`: the rules.
- `Internal\Group\Servers`, `ServerConnections`, `Watch` and `Member`: the rules at work, the connections of one server, a watch, and what a pool's connection tells the rules.
- `Internal\StreamWait` and `SeveralStreams`, `Internal\Group\Opening` and `Openings`: connections opened beside each other without an event loop. `tests/Unit/FrozenServerTest.php` stops the process of a real server by a signal.
- `ServerMemory`, with `Internal\Group\FirstAsked` and `ApcuMemory`: what a process leaves for the next.
- `Internal\Group\Attempts` and `Settling`: the attempts of one call, and the question about a lost `COMMIT`.
- `tests/Kit/GroupRulesKitTest.php` and `tests/Kit/GroupsKitTest.php`: the kit's traces and scenarios. `tests/Support/GroupWorld.php` and `tests/Support/GroupStorm.php`: the random worlds, of the rules and of the whole pool.

## References

- [Several servers](../../spec/Clients/server-groups.md) and [the server group protocol](../../spec/Protocol/server-groups.md).
- [The PHP client](php-client.md).
- Michael Mitzenmacher, *The Power of Two Choices in Randomized Load Balancing*, IEEE Transactions on Parallel and Distributed Systems 12(10), 2001. <https://doi.org/10.1109/71.963420>
- Revolt, *The event loop for PHP*: `EventLoop::unreference`. <https://revolt.run/>
