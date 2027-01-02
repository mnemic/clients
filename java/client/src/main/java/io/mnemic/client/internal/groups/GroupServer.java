// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.groups;

import io.mnemic.client.internal.protocol.Address;
import io.mnemic.client.internal.protocol.ServerReport;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Set;
import org.jspecify.annotations.Nullable;

/**
 * What a client knows of one server: the facts {@link GroupRules} keeps and alone changes. A reader outside the rules holds
 * their lock.
 */
public final class GroupServer {
    /** Whether a server gets new work. */
    public enum State {
        /** It was never checked. */
        NEW,
        /** It answers, and gets new work. */
        UP,
        /** Something failed, and the check that says more is under way. */
        SUSPECT,
        /** It cannot be reached. */
        DOWN,
        /** It refused the user, presents a certificate the client does not trust, or is not of the client's group. */
        REFUSED
    }

    /** The starts of a server that another replaced, as many as a client remembers. */
    private static final int REPLACED = 4;

    /** The order the client learned of its servers in. */
    final int order;

    @Nullable
    String id;

    /** The given addresses that led to it, in the order it was found there. */
    final List<Address> given = new ArrayList<>();

    /** The address the client's list names. */
    @Nullable
    Address told;

    /** The address in use. */
    Address address;

    State state = State.NEW;

    @Nullable
    ServerReport report;

    /** The start whose report named it last, or {@code null}. */
    @Nullable
    Long named;

    /** When the report arrived, in the order of all of them. */
    long reported;

    /** When the claim to take writes in its report's epoch came first, in the same order; 0 without one. */
    long claimed;

    /** The starts that told something and that none replaced, and the last ones another replaced. */
    private final Set<Long> starts = new LinkedHashSet<>();

    private final ArrayDeque<Long> replaced = new ArrayDeque<>();

    /** The number of the check that runs, and the address it asks; 0 while none does. */
    long check;

    @Nullable
    Address checkAddress;

    /** The number of the check whose connection is the open watch; 0 without one. */
    long watch;

    boolean checkedBefore;
    long lastCheckAt;
    long nextCheckAt;
    long step;
    long nextPingAt;

    /** Whether it refused the last check for now, so that the next one waits though the server is up. */
    boolean putOff;

    double roundTrip = Double.NaN;
    int inUse;

    /** Whether it may hold idle connections, having been up since they last closed. */
    boolean mayHoldIdle;

    /** Whether it carries sessions to another server on some connections. */
    boolean carries;

    /** Why it is refused, and when in the order of the events; {@code null} for another group. */
    @Nullable
    Failure refusal;

    long refusedOrder;

    @Nullable
    Throwable lastFailure;

    long lastFailureAt;
    boolean gone;

    /** The connections the pool holds to it. */
    private @Nullable Object pool;

    GroupServer(int order, Address address) {
        this.order = order;
        this.address = address;
    }

    /** Its id in the group, or {@code null} until a server answered at its address. */
    public @Nullable String id() {
        return id;
    }

    /** The address in use. */
    public Address address() {
        return address;
    }

    /** Whether it gets new work. */
    public State state() {
        return state;
    }

    /** Whether the client knows it no more. */
    public boolean gone() {
        return gone;
    }

    /** What it last told of itself. */
    public @Nullable ServerReport report() {
        return report;
    }

    /** The average round trip its watch measured in milliseconds, or NaN. */
    public double roundTripMs() {
        return roundTrip;
    }

    /** The last failure on a connection to it, or {@code null}. */
    public @Nullable Throwable lastFailure() {
        return lastFailure;
    }

    /** When that failure came, in the time of the rules. */
    public long lastFailureAt() {
        return lastFailureAt;
    }

    /** What the pool keeps for the server. */
    public @Nullable Object pool() {
        return pool;
    }

    /** Keeps the pool's part for the server. */
    public void pool(@Nullable Object kept) {
        this.pool = kept;
    }

    /** Whether its report says that it takes writes in this epoch. */
    boolean claims(long epoch) {
        return report != null && report.has(ServerReport.TAKES_WRITES) && report.epoch() == epoch;
    }

    /** Its addresses in the order they are tried: the given ones that led to it, and then the told one. */
    List<Address> addresses() {
        List<Address> all = new ArrayList<>(given);
        if (told != null && !holds(all, told)) {
            all.add(told);
        }
        return all;
    }

    static boolean holds(List<Address> addresses, Address address) {
        return addresses.stream().anyMatch(address::same);
    }

    /** Whether a report is newer than the last of this server, whose start none replaced. */
    boolean newer(ServerReport next) {
        if (replaced.contains(next.instance())) {
            return false;
        }
        return report == null || report.instance() != next.instance() || next.number() > report.number();
    }

    /**
     * Takes a newer report. One that names its server replaces every start heard of before its own, those that named nobody
     * among them. One heard of after its own may run already, and one that names nobody may come from another server and
     * replaces none.
     */
    void take(ServerReport next, long order) {
        boolean claimedBefore = claims(next.epoch());
        report = next;
        reported = order;
        claimed = next.has(ServerReport.TAKES_WRITES) ? (claimedBefore ? claimed : order) : 0;
        if (next.self() != ServerReport.NONE) {
            named = next.instance();
            for (long start : List.copyOf(starts)) {
                if (start == next.instance()) {
                    break;
                }
                starts.remove(start);
                replaced.addLast(start);
                if (replaced.size() > REPLACED) {
                    replaced.removeFirst();
                }
            }
        }
        starts.add(next.instance());
    }

    /** The id, or the address of a server without one, with the address where it is not the server's own. */
    @Override
    public String toString() {
        return id == null ? address.text() : id + "@" + address.text();
    }
}
