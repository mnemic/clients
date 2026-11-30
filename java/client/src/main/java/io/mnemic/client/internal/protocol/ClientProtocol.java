// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import io.mnemic.client.ConnectionException;
import io.mnemic.client.ErrorClass;
import io.mnemic.client.FaultCategory;
import io.mnemic.client.MnemicException;
import io.mnemic.client.ProtocolException;
import io.mnemic.client.RequestOutcome;
import io.mnemic.client.SessionState;
import io.mnemic.client.SessionTerminatedException;
import io.mnemic.client.SubscriptionKind;
import io.mnemic.client.schema.ResultSchema;
import java.io.ByteArrayOutputStream;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashMap;
import java.util.Iterator;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.function.BiFunction;
import org.jspecify.annotations.Nullable;

/**
 * The protocol state of one client connection, without I/O: requests become bytes to write, bytes read become events.
 *
 * <p>The core owns no socket, timer or thread and is not thread-safe; its transport serializes calls to it. A transport
 * calls {@link #connect}, {@link #execute}, {@link #resetSession}, {@link #cancel} and {@link #ping}, writes what
 * {@link #dataToSend()} returns, feeds what it reads to {@link #receiveData} and the end of the stream to
 * {@link #receiveEof()}, and acts on the events they return. The core keeps the protocol's rules: nonzero request
 * identifiers that are never reused, the pending-request window of 64 requests and 16 MiB, the answer grammar of each
 * request and the order answers arrive in, the session state, the subscription routes and their kinds, the heartbeat's
 * echoes, the schema levels, and the faults that end a connection.
 */
public final class ClientProtocol {
    /** The requests a client keeps awaiting their terminal answers at once, the running one included. */
    public static final int MAX_PENDING_REQUESTS = 64;

    /** The bytes the bodies of the requests awaiting their answers hold together. */
    public static final int MAX_PENDING_BYTES = 16_777_216;

    /** The largest frame length a client sends before a Connect succeeded, the opcode included. */
    public static final int MAX_UNAUTHENTICATED_LENGTH = 16_384;

    /** The largest frame length a client sends after a Connect succeeded, the opcode included. */
    public static final int MAX_LENGTH = 16_777_216;

    /** The last request identifier. */
    public static final long MAX_REQUEST_ID = 0xFFFF_FFFFL;

    /** The bytes of a Ping's payload a Pong echoes. */
    public static final int MAX_ECHO = 64;

    /** Where a connection is in its life. */
    public enum State {
        /** Requests may be sent. */
        OPEN,
        /** The server ended the session with SessionTerminated; every request fails with it. */
        TERMINATED,
        /** The server broke the protocol; the connection is closed. */
        FAULTED,
        /** The stream ended, a session reset failed, or the connection was closed here. */
        CLOSED
    }

    /** The three requests, each with its own answer grammar. */
    public enum Kind {
        /** A Connect. */
        CONNECT,
        /** A ResetSession. */
        RESET_SESSION,
        /** An ExecuteMql. */
        EXECUTE_MQL
    }

    private static final class Request {
        final long id;
        final Kind kind;
        final int opcode;
        byte[] body;
        final int size;
        final int flags;
        final String dbName;
        boolean written;
        boolean cancel;

        @Nullable
        RowDecoder decoder;

        Request(long id, Kind kind, int opcode, byte[] body, int flags, String dbName) {
            this.id = id;
            this.kind = kind;
            this.opcode = opcode;
            this.body = body;
            this.size = body.length;
            this.flags = flags;
            this.dbName = dbName;
        }
    }

    private final FrameReader reader = new FrameReader();
    private final ByteArrayOutputStream out = new ByteArrayOutputStream();
    private final LinkedHashMap<Long, Request> inFlight = new LinkedHashMap<>();
    private final ArrayDeque<Request> deferred = new ArrayDeque<>();
    private final Map<String, SubscriptionKind> routes = new HashMap<>();
    private final ArrayDeque<byte[]> pings = new ArrayDeque<>();
    private long nextId = 1;
    private long inFlightBytes;
    private State state = State.OPEN;
    private @Nullable MnemicException end;
    private Event.@Nullable SessionTerminated terminated;
    private boolean authenticated;
    private boolean bound;

    /** The database the session is bound to, byte for byte as its Connect named it, whose levels only rise. */
    private String boundDatabase = "";

    private @Nullable String serverVersion;
    private int schemaLevel;
    private int schemaFloor;
    private SessionState sessionState = SessionState.NONE;
    private boolean sessionDirty;

    // State

    /** Where the connection is in its life. */
    public State state() {
        return state;
    }

    /** Whether a Connect succeeded on the connection. */
    public boolean authenticated() {
        return authenticated;
    }

    /** Whether the last successful Connect bound a database, rather than opening a server-level connection. */
    public boolean bound() {
        return bound;
    }

    /** The server's release from the last Connect-Ok, for diagnostics only. */
    public @Nullable String serverVersion() {
        return serverVersion;
    }

    /** The bound database's schema level: from the Connect-Ok, raised by every SchemaChanged and Reset-Ok. */
    public int schemaLevel() {
        return schemaLevel;
    }

    /** The session state the last terminal answer reported. */
    public SessionState sessionState() {
        return sessionState;
    }

    /**
     * Whether any answer since the last successful Connect or ResetSession reported a nonzero session state, so a pool
     * resets the session before another caller uses it.
     */
    public boolean sessionDirty() {
        return sessionDirty;
    }

    /** The requests still awaiting their terminal answers, written or waiting for room in the window. */
    public int pendingRequests() {
        return inFlight.size() + deferred.size();
    }

    /** Whether every request identifier was used, so the connection can send no further request. */
    public boolean exhausted() {
        return nextId > MAX_REQUEST_ID;
    }

    /** The subscriptions the core routes pushes for, by identifier, with the kind each one's MqlOk named. */
    public Map<String, SubscriptionKind> subscriptions() {
        return Collections.unmodifiableMap(new HashMap<>(routes));
    }

    /** Why the connection is no longer open, when it ended on a failure. */
    public @Nullable MnemicException error() {
        return end;
    }

    /** Whether a request was written to the stream, as opposed to waiting for room in the window. */
    public boolean written(long requestId) {
        Request request = inFlight.get(requestId);
        return request != null && request.written;
    }

    // Requests

    /**
     * Queues a Connect; an empty or white-space database name opens a server-level connection.
     *
     * @return the request's identifier
     */
    public long connect(String dbName, String user, String password) {
        checkOpen();
        long id = peekId();
        byte[] body = Frames.connect(id, dbName, user, password);
        checkSize(body.length);
        nextId++;
        return submit(new Request(id, Kind.CONNECT, Frames.CONNECT, body, 0, dbName));
    }

    /**
     * Queues a ResetSession, which returns the session to the state a successful Connect leaves.
     *
     * @return the request's identifier
     */
    public long resetSession() {
        checkOpen();
        long id = peekId();
        nextId++;
        return submit(new Request(id, Kind.RESET_SESSION, Frames.RESET_SESSION, Frames.resetSession(id), 0, ""));
    }

    /**
     * Queues an ExecuteMql; it is written as soon as the pending-request window has room for it. What the request holds
     * is checked before the connection is, so a request is refused for what it holds whether the session ended or not,
     * and only one the connection could carry is refused for the session's end.
     *
     * @return the request's identifier
     * @throws IllegalArgumentException for text or a parameter the protocol cannot carry, or a frame over the limit
     */
    public long execute(String mql, Map<String, ?> parameters, Frames.ExecuteOptions options) {
        byte[] body = Frames.executeMql(nextId, mql, parameters, options);
        checkSize(body.length);
        checkOpen();
        long id = peekId();
        nextId++;
        return submit(new Request(id, Kind.EXECUTE_MQL, Frames.EXECUTE_MQL, body, options.flags(), ""));
    }

    /**
     * Asks the server to stop an ExecuteMql still awaiting its answer. Nothing is sent for a request that is settled,
     * unknown, already cancelled, or a Connect or ResetSession, which cannot be cancelled; a request not written yet is
     * cancelled as soon as it is. The request's own terminal answer settles it.
     *
     * @return whether a CancelRequest was queued, or will be once the request is written
     * @throws IllegalStateException before a Connect succeeded, when a CancelRequest would close the connection
     */
    public boolean cancel(long requestId) {
        checkOpen();
        if (!authenticated) {
            throw new IllegalStateException("A request cannot be cancelled before a Connect succeeded.");
        }
        Request request = inFlight.get(requestId);
        if (request == null) {
            for (Request waiting : deferred) {
                if (waiting.id == requestId) {
                    request = waiting;
                    break;
                }
            }
        }
        if (request == null || request.kind != Kind.EXECUTE_MQL || request.cancel) {
            return false;
        }
        request.cancel = true;
        if (request.written) {
            write(Frames.CANCEL_REQUEST, Frames.cancelRequest(requestId));
        }
        return true;
    }

    /**
     * Withdraws a request still waiting for room in the pending-request window, which so never reaches the server and
     * has no effect on the session; a request already written cannot be withdrawn.
     *
     * @return whether the request was waiting and is withdrawn
     */
    public boolean withdraw(long requestId) {
        Iterator<Request> waiting = deferred.iterator();
        while (waiting.hasNext()) {
            if (waiting.next().id == requestId) {
                waiting.remove();
                return true;
            }
        }
        return false;
    }

    /**
     * Queues a Ping. Its Pong echoes the payload's first 64 bytes, and Pongs arrive in the order of the Pings.
     *
     * @throws IllegalArgumentException for a payload over the frame limit in force
     */
    public void ping(byte[] payload) {
        checkOpen();
        checkSize(payload.length);
        pings.addLast(Arrays.copyOf(payload, Math.min(payload.length, MAX_ECHO)));
        write(Frames.PING, payload.clone());
    }

    /** Stops routing a subscription, as once its UNSUBSCRIBE was answered; later pushes for it are ignored. */
    public boolean releaseSubscription(String subscriptionId) {
        return routes.remove(subscriptionId) != null;
    }

    /** Whether bytes wait to be written. */
    public boolean hasDataToSend() {
        return out.size() > 0;
    }

    /** The bytes to write, in order; each call returns what accumulated since the last. */
    public byte[] dataToSend() {
        byte[] data = out.toByteArray();
        out.reset();
        return data;
    }

    /**
     * Closes the connection here: every request still awaiting its answer fails, every subscription ends without an
     * error, and nothing more is sent.
     */
    public List<Event> close() {
        List<Event> events = new ArrayList<>();
        if (state != State.OPEN && state != State.TERMINATED) {
            return events;
        }
        dropRoutes(events, null);
        failAll(
                events,
                (request, written) -> new ConnectionException(
                        "The connection was closed before the request was answered.",
                        written ? RequestOutcome.UNKNOWN : RequestOutcome.NOT_SENT,
                        null));
        state = State.CLOSED;
        out.reset();
        events.add(new Event.ConnectionClosed(null));
        return events;
    }

    // Bytes read

    /** Feeds bytes read from the stream; returns the events of every frame they complete. */
    public List<Event> receiveData(byte[] data, int offset, int length) {
        List<Event> events = new ArrayList<>();
        if (state == State.FAULTED || state == State.CLOSED) {
            return events;
        }
        try {
            reader.feed(data, offset, length);
            // A connection a frame closed, such as a failed reset or SessionTerminated, reads nothing behind it.
            while (state == State.OPEN) {
                FrameReader.Frame frame = reader.next();
                if (frame == null) {
                    break;
                }
                receiveFrame(frame.opcode(), frame.body(), events);
            }
        } catch (Malformed malformed) {
            fault(malformed, events);
        }
        return events;
    }

    /** Feeds a whole array of bytes read from the stream. */
    public List<Event> receiveData(byte[] data) {
        return receiveData(data, 0, data.length);
    }

    /** The server's stream ended. */
    public List<Event> receiveEof() {
        List<Event> events = new ArrayList<>();
        if (state == State.FAULTED || state == State.CLOSED) {
            return events;
        }
        if (state == State.TERMINATED) {
            state = State.CLOSED;
            events.add(new Event.ConnectionClosed(null));
            return events;
        }
        try {
            reader.endOfStream();
        } catch (Malformed malformed) {
            fault(malformed, events);
            return events;
        }
        endStream("The server closed the connection before the request was answered.", null, events);
        return events;
    }

    /** The transport failed: the stream can no longer be read or written. */
    public List<Event> connectionLost(Throwable cause) {
        List<Event> events = new ArrayList<>();
        if (state == State.FAULTED || state == State.CLOSED) {
            return events;
        }
        if (state == State.TERMINATED) {
            state = State.CLOSED;
            events.add(new Event.ConnectionClosed(null));
            return events;
        }
        endStream("The connection failed before the request was answered: " + cause.getMessage(), cause, events);
        return events;
    }

    // Internals

    /**
     * Refuses a request because the connection already ended, with a failure that reports that end, whatever ended it,
     * as telemetry and a transaction function read it: the notice's after SessionTerminated, before the stream's end
     * behind it and after it alike; a {@link ProtocolException} of the fault's category, carrying it, after a fault; and
     * otherwise a {@link ConnectionException} carrying the end's own failure, none when the connection was closed here,
     * as the application's close does.
     */
    private void checkOpen() {
        Event.SessionTerminated notice = terminated;
        if (notice != null) {
            // Every request sent after the notice fails with it, before and after the stream ended behind it.
            throw new SessionTerminatedException(notice.errorClass(), notice.code(), notice.message(), null);
        }
        switch (state) {
            case OPEN -> {}
            case TERMINATED -> throw new IllegalStateException("A terminated connection without its notice.");
            case FAULTED -> {
                ProtocolException fault = (ProtocolException) Objects.requireNonNull(end);
                throw new ProtocolException(
                        "The connection faulted and is closed.", fault.category(), RequestOutcome.NOT_SENT, fault);
            }
            case CLOSED -> throw new ConnectionException("The connection is closed.", RequestOutcome.NOT_SENT, end);
            default -> throw new IllegalStateException(state.toString());
        }
    }

    /** The identifier the next request takes, refusing once every identifier was used. */
    private long peekId() {
        if (nextId > MAX_REQUEST_ID) {
            throw new IllegalStateException("The connection used every request identifier; open a new connection.");
        }
        return nextId;
    }

    private void checkSize(int bodyLength) {
        int limit = authenticated ? MAX_LENGTH : MAX_UNAUTHENTICATED_LENGTH;
        if ((long) bodyLength + 1 > limit) {
            throw new IllegalArgumentException(
                    "The frame would be " + (bodyLength + 1L) + " bytes long, above the " + limit + " in force.");
        }
    }

    private long submit(Request request) {
        checkSize(request.body.length);
        deferred.addLast(request);
        pump();
        return request.id;
    }

    private void pump() {
        while (!deferred.isEmpty() && state == State.OPEN) {
            Request request = deferred.peekFirst();
            int size = request.size;
            if (inFlight.size() >= MAX_PENDING_REQUESTS
                    || (!inFlight.isEmpty() && inFlightBytes + size > MAX_PENDING_BYTES)) {
                return;
            }
            deferred.pollFirst();
            request.written = true;
            inFlight.put(request.id, request);
            inFlightBytes += size;
            write(request.opcode, request.body);
            request.body = new byte[0];
            if (request.cancel) {
                write(Frames.CANCEL_REQUEST, Frames.cancelRequest(request.id));
            }
        }
    }

    private void write(int opcode, byte[] body) {
        out.writeBytes(Frames.frame(opcode, body));
    }

    private void settle(Request request, @Nullable SessionState settled) {
        inFlight.remove(request.id);
        inFlightBytes -= request.size;
        if (settled != null) {
            sessionState = settled;
            if (!settled.isEmpty()) {
                sessionDirty = true;
            }
        }
        pump();
    }

    private void receiveFrame(int opcode, byte[] body, List<Event> events) {
        switch (opcode) {
            case Frames.OK, Frames.ERROR, Frames.RESULT_SCHEMA, Frames.ROW, Frames.RESULT_END, Frames.MQL_OK ->
                receiveAnswer(opcode, body, events);
            case Frames.PONG -> {
                Event.Pong pong = Frames.pong(body);
                byte[] expected = pings.pollFirst();
                if (expected == null) {
                    throw Malformed.of(FaultCategory.CORRELATION, "A Pong answers no Ping.");
                }
                if (!Arrays.equals(expected, pong.echo())) {
                    throw Malformed.of(
                            FaultCategory.CORRELATION, "A Pong does not echo the payload of the Ping it answers.");
                }
                events.add(pong);
            }
            case Frames.CHANGE_NOTIFICATION -> {
                Event.ChangeNotification notification = Frames.changeNotification(body);
                SubscriptionKind kind =
                        notification.sourceCollection() == null ? SubscriptionKind.CHANGE : SubscriptionKind.DEPENDENCY;
                if (route(notification.subscriptionId(), kind)) {
                    events.add(notification);
                }
            }
            case Frames.PLUGIN_NOTIFICATION -> {
                Event.PluginNotification plugin = Frames.pluginNotification(body);
                if (route(plugin.subscriptionId(), SubscriptionKind.PLUGIN)) {
                    events.add(plugin);
                }
            }
            case Frames.SUBSCRIPTION_ENDED -> {
                Event.SubscriptionEnded ended = Frames.subscriptionEnded(body);
                SubscriptionKind routed = routes.get(ended.subscriptionId());
                if (routed == SubscriptionKind.PLUGIN) {
                    throw Malformed.body("A SubscriptionEnded names a plugin subscription, which never gets one.");
                }
                if (routed != null) {
                    routes.remove(ended.subscriptionId());
                    events.add(ended);
                }
            }
            case Frames.SCHEMA_CHANGED -> {
                Event.SchemaChanged changed = Frames.schemaChanged(body);
                if (!bound) {
                    throw Malformed.body("A SchemaChanged arrived on a connection bound to no database.");
                }
                if (changed.schemaLevel() <= schemaFloor) {
                    throw Malformed.body("A SchemaChanged reports level " + changed.schemaLevel() + ", not above the "
                            + schemaFloor + " already reported.");
                }
                schemaFloor = changed.schemaLevel();
                schemaLevel = changed.schemaLevel();
                events.add(changed);
            }
            case Frames.SESSION_TERMINATED -> {
                Event.SessionTerminated notice = Frames.sessionTerminated(body);
                terminated = notice;
                events.add(notice);
                failAll(
                        events,
                        (request, written) -> new SessionTerminatedException(
                                notice.errorClass(), notice.code(), notice.message(), null));
                dropRoutes(
                        events,
                        new SessionTerminatedException(notice.errorClass(), notice.code(), notice.message(), null));
                state = State.TERMINATED;
                out.reset();
            }
            default ->
                throw Malformed.of(FaultCategory.OPCODE, "0x%02x is no opcode a server sends.".formatted(opcode));
        }
    }

    /** Whether a push reaches a routed subscription; one its subscription's kind does not allow is malformed. */
    private boolean route(String subscriptionId, SubscriptionKind kind) {
        SubscriptionKind known = routes.get(subscriptionId);
        if (known == null) {
            return false;
        }
        if (known != kind) {
            throw Malformed.body("The " + known + " subscription '" + subscriptionId + "' got a " + kind + " push.");
        }
        return true;
    }

    private void receiveAnswer(int opcode, byte[] body, List<Event> events) {
        long requestId = Frames.requestIdOf(body);
        Request request = inFlight.get(requestId);
        if (request == null) {
            throw Malformed.of(
                    FaultCategory.CORRELATION, "An answer names request " + requestId + ", which awaits no answer.");
        }
        Event.ErrorFrame error = opcode == Frames.ERROR ? Frames.error(body) : null;
        Iterator<Long> oldest = inFlight.keySet().iterator();
        if (oldest.next() != requestId
                && !(error != null
                        && error.errorClass() == ErrorClass.RESOURCE_PRESSURE
                        && error.code().equals("REQUEST_QUEUE_FULL"))) {
            throw Malformed.of(
                    FaultCategory.ORDER,
                    "Request " + requestId + " was answered before the requests sent ahead of it.");
        }
        if (error != null) {
            settle(request, error.sessionState());
            events.add(error);
            if (request.kind == Kind.RESET_SESSION) {
                resetFailed(error, events);
            }
            return;
        }
        if (request.kind == Kind.EXECUTE_MQL) {
            receiveStatementAnswer(request, opcode, body, events);
        } else if (opcode != Frames.OK) {
            throw Malformed.of(
                    FaultCategory.GRAMMAR,
                    "A " + request.kind + " is answered with the opcode 0x%02x.".formatted(opcode));
        } else if (request.kind == Kind.CONNECT) {
            connected(request, Frames.connectOk(body), events);
        } else {
            reset(request, Frames.resetOk(body), events);
        }
    }

    private void receiveStatementAnswer(Request request, int opcode, byte[] body, List<Event> events) {
        switch (opcode) {
            case Frames.ROW -> {
                RowDecoder decoder = request.decoder;
                if (decoder == null) {
                    throw Malformed.of(FaultCategory.GRAMMAR, "A Row arrived before its ResultSchema.");
                }
                events.add(new Event.RowReceived(request.id, decoder.decode(body, 4), body.length));
            }
            case Frames.RESULT_SCHEMA -> {
                if (request.decoder != null) {
                    throw Malformed.of(FaultCategory.GRAMMAR, "A second ResultSchema arrived for one request.");
                }
                ResultSchema schema = SchemaDecoder.decode(body, 4);
                request.decoder = new RowDecoder(schema);
                events.add(new Event.SchemaReceived(request.id, schema));
            }
            case Frames.RESULT_END -> {
                if (request.decoder == null) {
                    throw Malformed.of(FaultCategory.GRAMMAR, "A ResultEnd arrived before its ResultSchema.");
                }
                Event.ResultEnd resultEnd = Frames.resultEnd(body);
                if ((request.flags & 0x01) == 0 && resultEnd.totalCount() != -1) {
                    throw Malformed.body("A ResultEnd carries a total count the request did not ask for.");
                }
                settle(request, resultEnd.sessionState());
                events.add(resultEnd);
            }
            case Frames.MQL_OK -> {
                if (request.decoder != null) {
                    throw Malformed.of(FaultCategory.GRAMMAR, "An MqlOk arrived after a ResultSchema.");
                }
                Event.MqlOk ok = Frames.mqlOk(body);
                String subscriptionId = ok.subscriptionId();
                SubscriptionKind kind = ok.subscriptionKind();
                if (subscriptionId != null && routes.containsKey(subscriptionId)) {
                    throw Malformed.body(
                            "An MqlOk names the subscription '" + subscriptionId + "', which the client still routes.");
                }
                if (subscriptionId != null && kind != null) {
                    // Routed with its kind before the next frame is read: the first push can follow at once.
                    routes.put(subscriptionId, kind);
                }
                settle(request, ok.sessionState());
                events.add(ok);
            }
            default ->
                throw Malformed.of(
                        FaultCategory.GRAMMAR, "An ExecuteMql is answered with the opcode 0x%02x.".formatted(opcode));
        }
    }

    private void connected(Request request, Event.ConnectOk ok, List<Event> events) {
        // Binding the same database again, byte for byte, keeps its levels rising; any other binding starts them anew.
        boolean rebinding = authenticated && bound && request.dbName.equals(boundDatabase);
        if (rebinding && ok.schemaLevel() < schemaFloor) {
            throw Malformed.body("A Connect-Ok of the database the connection is bound to reports level "
                    + ok.schemaLevel() + ", below the level " + schemaFloor + " read before it.");
        }
        settle(request, null);
        sessionState = SessionState.NONE;
        sessionDirty = false;
        authenticated = true;
        bound = !Text.isBlank(request.dbName);
        boundDatabase = request.dbName;
        serverVersion = ok.serverVersion();
        schemaLevel = ok.schemaLevel();
        schemaFloor = rebinding ? Math.max(schemaFloor, ok.schemaLevel()) : ok.schemaLevel();
        events.add(ok);
        // The new session replaces the old one, whose subscriptions end without SubscriptionEnded.
        dropRoutes(events, null);
    }

    private void reset(Request request, Event.ResetOk ok, List<Event> events) {
        if (ok.schemaLevel() < schemaFloor) {
            throw Malformed.body("A Reset-Ok reports level " + ok.schemaLevel() + ", below the level " + schemaFloor
                    + " read before it.");
        }
        settle(request, null);
        sessionState = SessionState.NONE;
        sessionDirty = false;
        schemaLevel = Math.max(schemaLevel, ok.schemaLevel());
        schemaFloor = Math.max(schemaFloor, ok.schemaLevel());
        events.add(ok);
        dropRoutes(events, null);
    }

    private void resetFailed(Event.ErrorFrame error, List<Event> events) {
        MnemicException reason = new ConnectionException(
                "The session reset failed, so the connection is closed: " + error.message(),
                RequestOutcome.NOT_SENT,
                null);
        dropRoutes(events, reason);
        failAll(
                events,
                (request, written) -> new ConnectionException(
                        "The session reset failed, so the connection is closed.",
                        written ? RequestOutcome.UNKNOWN : RequestOutcome.NOT_SENT,
                        reason));
        state = State.CLOSED;
        end = reason;
        out.reset();
        events.add(new Event.ConnectionClosed(reason));
    }

    private void dropRoutes(List<Event> events, @Nullable MnemicException error) {
        for (String subscriptionId : routes.keySet()) {
            events.add(new Event.RouteClosed(subscriptionId, error));
        }
        routes.clear();
    }

    private void failAll(List<Event> events, BiFunction<Request, Boolean, MnemicException> failure) {
        List<Request> pending = new ArrayList<>(inFlight.values());
        pending.addAll(deferred);
        for (Request request : pending) {
            events.add(new Event.RequestFailed(request.id, failure.apply(request, request.written), request.written));
        }
        inFlight.clear();
        deferred.clear();
        inFlightBytes = 0;
        pings.clear();
    }

    private void fault(Malformed malformed, List<Event> events) {
        ProtocolException error =
                new ProtocolException(malformed.message(), malformed.category(), RequestOutcome.UNKNOWN, null);
        dropRoutes(events, error);
        failAll(
                events,
                (request, written) -> new ProtocolException(
                        malformed.message(),
                        malformed.category(),
                        written ? RequestOutcome.UNKNOWN : RequestOutcome.NOT_SENT,
                        null));
        state = State.FAULTED;
        end = error;
        out.reset();
        events.add(new Event.ConnectionClosed(error));
    }

    private void endStream(String message, @Nullable Throwable cause, List<Event> events) {
        ConnectionException error = new ConnectionException(message, RequestOutcome.UNKNOWN, cause);
        dropRoutes(events, error);
        failAll(
                events,
                (request, written) -> new ConnectionException(
                        message, written ? RequestOutcome.UNKNOWN : RequestOutcome.NOT_SENT, cause));
        state = State.CLOSED;
        end = error;
        out.reset();
        events.add(new Event.ConnectionClosed(error));
    }
}
