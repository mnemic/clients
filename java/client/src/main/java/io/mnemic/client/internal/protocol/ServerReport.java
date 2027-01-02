// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import java.util.ArrayList;
import java.util.HashSet;
import java.util.HexFormat;
import java.util.List;
import java.util.Set;
import java.util.UUID;
import java.util.regex.Pattern;
import org.jspecify.annotations.Nullable;

/**
 * What a server tells of its server group: which servers hold the same data, which one takes writes, and what it serves
 * itself.
 *
 * @param groupId the group's identity
 * @param instance the eight bytes the server drew when it started, only ever compared for equality
 * @param number the report's number within {@code instance}, 1 or more
 * @param epoch the number that rises each time another server takes the writes, never negative
 * @param revision the version of the server list
 * @param flags what the server does, a bit each
 * @param stalenessMs the milliseconds its data is behind at most, or {@link #STALENESS_UNKNOWN}
 * @param reason why it takes no writes, a stable code, or empty
 * @param self the index in the list of the server that wrote the report, or {@link #NONE}
 * @param writable the index of the server it believes takes writes, or {@link #NONE}
 * @param servers the servers of the group
 */
public record ServerReport(
        UUID groupId,
        long instance,
        long number,
        long epoch,
        Revision revision,
        int flags,
        long stalenessMs,
        String reason,
        int self,
        int writable,
        List<Server> servers) {
    /** The server takes writes now. */
    public static final int TAKES_WRITES = 0x01;

    /** The server answers a declared read with current data. */
    public static final int CURRENT_READS = 0x02;

    /** The server answers a declared read that allows data up to an age. */
    public static final int STALE_READS = 0x04;

    /** The server answers {@code SHOW TRANSACTION OUTCOME}. */
    public static final int TRANSACTION_OUTCOMES = 0x08;

    /** The index that names no server. */
    public static final int NONE = 255;

    /** The {@code stalenessMs} of a server that does not know how far its data is behind. */
    public static final long STALENESS_UNKNOWN = 0xFFFF_FFFFL;

    /** The most servers a report lists. */
    public static final int MAX_SERVERS = 64;

    private static final int MAX_BYTES = 24_576;
    private static final int ALL_FLAGS = 0x0F;
    private static final Pattern REASON = Pattern.compile("[A-Z][A-Z0-9_]{0,63}");

    /**
     * A server of the list.
     *
     * @param id its name in the group, compared byte for byte
     * @param address where a client connects to it
     * @param fingerprint the canonical text of its certificate's fingerprint, or {@code null}
     */
    public record Server(
            String id, Address address, @Nullable String fingerprint) {}

    /**
     * The version of a server list: 16 bytes compared from the first, as unsigned bytes, the higher the newer.
     *
     * @param high the first eight bytes, the first of them the highest
     * @param low the last eight
     */
    public record Revision(long high, long low) implements Comparable<Revision> {
        @Override
        public int compareTo(Revision other) {
            int byHigh = Long.compareUnsigned(high, other.high);
            return byHigh != 0 ? byHigh : Long.compareUnsigned(low, other.low);
        }

        /** The 16 bytes in hexadecimal. */
        @Override
        public String toString() {
            return HexFormat.of().toHexDigits(high) + HexFormat.of().toHexDigits(low);
        }
    }

    /** Keeps the servers as they are. */
    public ServerReport {
        servers = List.copyOf(servers);
    }

    /** Whether the server's flags hold this one. */
    public boolean has(int flag) {
        return (flags & flag) != 0;
    }

    /**
     * Whether the report, read after another on the same connection, is newer: one of the same start with a higher number,
     * or one of another start of the server.
     */
    boolean newerThan(@Nullable ServerReport before) {
        return before == null || instance != before.instance || number > before.number;
    }

    /** The server that wrote the report, or {@code null} when it is not in its own list. */
    public @Nullable Server own() {
        return self == NONE ? null : servers.get(self);
    }

    /** The server it believes takes writes, or {@code null} when it knows none. */
    public @Nullable Server named() {
        return writable == NONE ? null : servers.get(writable);
    }

    /** A ServerGroup's body, which is one report and nothing else. */
    static ServerReport of(byte[] body) {
        return read(new WireReader(body, "A ServerGroup"));
    }

    /** The report that ends a body, to its last byte; one that breaks any rule of its layout is malformed. */
    static ServerReport read(WireReader reader) {
        if (reader.remaining() > MAX_BYTES) {
            throw Malformed.body(
                    "A server group's report of " + reader.remaining() + " bytes is longer than " + MAX_BYTES + ".");
        }
        UUID groupId = reader.nonzeroGuid("group");
        long instance = reader.i64("the instance");
        long number = reader.i64("the report's number");
        require(number >= 1, "number is below 1");
        long epoch = reader.i64("the epoch");
        require(epoch >= 0, "epoch is negative");
        Revision revision = new Revision(
                Long.reverseBytes(reader.i64("the revision")), Long.reverseBytes(reader.i64("the revision")));
        int flags = reader.u8("the report's flags");
        require((flags & ~ALL_FLAGS) == 0, "flags hold an undefined bit");
        boolean writes = (flags & TAKES_WRITES) != 0;
        long stalenessMs = reader.u32("the staleness");
        String reason = reader.text(reader.u8("the reason's length"), "the reason");
        require(reason.isEmpty() || REASON.matcher(reason).matches(), "reason is no code of at most 64 characters");
        require(reason.isEmpty() || !writes, "reason stands beside the flag that it takes writes");
        int self = reader.u8("the server's own index");
        int writable = reader.u8("the index of the server that takes writes");
        int count = reader.u8("the number of servers");
        require(count <= MAX_SERVERS, "list holds more than 64 servers");
        require(self == NONE || self < count, "own index is outside its list");
        require(writable == NONE || writable < count, "writable index is outside its list");
        require(writes == (self != NONE && writable == self), "flag and index of the server that takes writes differ");
        require(
                self != NONE || (flags & (TAKES_WRITES | CURRENT_READS | STALE_READS)) == 0,
                "server serves something and is not in its own list");
        List<Server> servers = new ArrayList<>(count);
        Set<String> ids = new HashSet<>();
        Set<String> addresses = new HashSet<>();
        for (int index = 0; index < count; index++) {
            int idLength = reader.u8("a server's id's length");
            require(idLength >= 1 && idLength <= 64, "server has an id that is not 1 to 64 bytes");
            String id = reader.text(idLength, "a server's id");
            require(ids.add(id), "list gives an id twice");
            int hostLength = reader.u8("a server's host's length");
            require(hostLength >= 1, "server has an empty host");
            String host = reader.text(hostLength, "a server's host");
            require(Address.isHost(host), "server has a host no URL can hold");
            int port = reader.u16("a server's port");
            require(port != 0, "server has the port 0");
            Address address = new Address(host, port);
            require(addresses.add(address.key()), "list gives an address twice");
            String fingerprint = reader.marker("a server's trust")
                    ? HexFormat.of().withUpperCase().formatHex(reader.bytes(32, "a server's fingerprint"))
                    : null;
            servers.add(new Server(id, address, fingerprint));
        }
        reader.finish();
        return new ServerReport(
                groupId, instance, number, epoch, revision, flags, stalenessMs, reason, self, writable, servers);
    }

    private static void require(boolean holds, String broken) {
        if (!holds) {
            throw Malformed.body("A server group's report is malformed: its " + broken + ".");
        }
    }
}
