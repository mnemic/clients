// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.groups;

import io.mnemic.client.Reads;
import io.mnemic.client.internal.protocol.Address;
import java.util.HashSet;
import java.util.Set;
import org.jspecify.annotations.Nullable;

/**
 * One attempt of a call that asks for a server, from {@link GroupRules#choose} until it has its connection or gave up. The
 * rules alone change it.
 */
public class GroupCall {
    /** What a call was given. */
    public sealed interface Given {}

    /**
     * A server to open a connection to, or to take an idle one of.
     *
     * @param server the server
     * @param address where to reach it
     * @param through whether the connection is one the server may take on to the server that takes writes, so that it does
     *     not ask for {@code ServedHere}
     */
    public record Chosen(GroupServer server, Address address, boolean through) implements Given {}

    /** No server fits now: the call is told when that changes. */
    public record Wait() implements Given {}

    /**
     * The call fails.
     *
     * @param why the reason
     * @param cause the failure of a server that is the reason, where the caller of the rules gave one
     */
    public record Failed(Reason why, @Nullable Throwable cause) implements Given {}

    /** Why a call got no server. */
    public enum Reason {
        /** Servers answer, and none takes writes. */
        NO_WRITABLE_SERVER,
        /** Servers answer, and none fits the read. */
        NO_READABLE_SERVER,
        /** No server answers. */
        NO_SERVER_ANSWERED,
        /** The addresses tell of two groups, of none though they are several, or not of the one the client accepts. */
        SERVERS_NOT_ONE_GROUP,
        /** The connection to the server chosen could not be opened. */
        OPENING,
        /** The server refused the user. */
        CREDENTIALS,
        /** The server refused the Connect for another reason than the user. */
        REFUSED_CONNECT,
        /** The server refused the Connect for now, each time the call asked. */
        REFUSED_FOR_NOW,
        /** The server's certificate is not trusted. */
        CERTIFICATE,
        /** The position to read after is of another group or database, or the server has no group. */
        AFTER,
        /** The pool is closed. */
        CLOSED
    }

    /** Waiting, the one value of it. */
    static final Wait WAIT = new Wait();

    /** Where a declared read may go, or {@code null} for work that goes to the server that takes writes. */
    final @Nullable Reads reads;

    /** The age the read allows, 0 for current data. */
    final long stalenessMs;

    final @Nullable Position after;
    final String database;

    /** The servers the call failed on. */
    final Set<GroupServer> failedOn;

    /** Two numbers from 0 up to 1 that decide between servers that fit alike. */
    final double first;

    final double second;

    /** The servers that did not carry the call on. */
    final Set<GroupServer> tried = new HashSet<>();

    long deadline;
    boolean startedAgain;

    /** The servers that refused its Connect, which it does not ask again. */
    final Set<GroupServer> refusedOn = new HashSet<>();

    /** Whether the server that takes writes has the last word, since those that only read refused it. */
    boolean onWritable;

    boolean chosenForWrites;

    /** What it fails with when no server takes it in time after one refused it, the first refusal. */
    @Nullable
    Failed refused;

    /** The servers that refused its Connect for now, the last such refusal, and when it may ask one of them again. */
    final Set<GroupServer> busyOn = new HashSet<>();

    @Nullable
    Failed busy;

    long busyStep;
    long notBefore = Long.MIN_VALUE;

    /** Whether it waits for that moment only, and for no server. */
    boolean pausing;

    @Nullable
    Given given;

    /**
     * An attempt of a call.
     *
     * @param reads where a declared read may go, or {@code null} for any other work
     * @param stalenessMs the age a declared read allows, 0 for current data
     * @param after the position a declared read shows the writes up to
     * @param database the call's database
     * @param failedOn the servers the call's earlier attempts failed on
     * @param first a number drawn from 0 up to 1
     * @param second another
     */
    public GroupCall(
            @Nullable Reads reads,
            long stalenessMs,
            @Nullable Position after,
            String database,
            Set<GroupServer> failedOn,
            double first,
            double second) {
        this.reads = reads == Reads.WRITABLE ? null : reads;
        this.stalenessMs = stalenessMs;
        this.after = after;
        this.database = database;
        this.failedOn = new HashSet<>(failedOn);
        this.first = first;
        this.second = second;
    }

    /** What the call was given last. */
    public @Nullable Given given() {
        return given;
    }

    /** The servers the call failed on, those of this attempt included. */
    public Set<GroupServer> failedOn() {
        return Set.copyOf(failedOn);
    }

    /** Whether the call only takes the server that takes writes. */
    boolean writes() {
        return reads == null || onWritable;
    }

    /** Whether the server that takes writes may serve the call. */
    boolean mayWrite() {
        return reads != Reads.READ_ONLY || onWritable;
    }
}
