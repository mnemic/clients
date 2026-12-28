// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.groups.GroupRules;
import io.mnemic.client.internal.groups.GroupTimers;
import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.internal.protocol.ServerReport;
import io.mnemic.client.internal.transport.ConnectionUrl;
import java.time.Duration;
import java.util.Set;
import java.util.concurrent.ScheduledThreadPoolExecutor;
import org.jspecify.annotations.Nullable;

/**
 * Opens a connection of its own, which stays on the server it chose: the one the URL names, or one that fits the URL's
 * {@code reads} where the URL names several addresses or that server says it is one of several and does not fit.
 */
final class SingleConnection {
    private SingleConnection() {}

    static WireConnection open(ConnectionUrl url, ConnectionOptions options) {
        PoolOptions choosing =
                PoolOptions.builder().connection(options).maxSize(1).build();
        ServerConnections.Settings settings = ServerConnections.Settings.of(url, choosing);
        WireConnection connection = null;
        if (settings.addresses().size() == 1) {
            connection = WireConnection.open(url, options);
            ServerReport report = connection.report();
            if (!settings.direct() && (report == null ? settings.group() != null : !fits(report, settings))) {
                connection.close();
                connection = null;
            }
        }
        if (connection == null) {
            connection = choose(url, choosing, settings);
        }
        if (settings.reads() != Reads.WRITABLE && connection.report() != null) {
            connection.declare(
                    settings.stalenessMs() == 0
                            ? Frames.ReadBounds.CURRENT
                            : new Frames.ReadBounds(settings.stalenessMs(), -1));
        }
        return connection;
    }

    private static boolean fits(ServerReport report, ServerConnections.Settings settings) {
        if (settings.group() != null && !settings.group().equals(report.groupId())) {
            return false;
        }
        boolean writes = report.has(ServerReport.TAKES_WRITES);
        boolean reads = GroupRules.serves(report, settings.stalenessMs(), GroupTimers.STANDARD);
        return switch (settings.reads()) {
            case WRITABLE, PREFER_WRITABLE -> writes;
            case READ_ONLY, PREFER_READ_ONLY -> reads && !writes;
            case NEAREST -> reads;
        };
    }

    /** Chooses as a pool does for one call, whose connection the caller then keeps, and leaves nothing else behind. */
    private static WireConnection choose(ConnectionUrl url, PoolOptions choosing, ServerConnections.Settings settings) {
        ScheduledThreadPoolExecutor scheduler = new ScheduledThreadPoolExecutor(
                1, Thread.ofVirtual().name("mnemic-connect-" + url.authority()).factory());
        scheduler.setRemoveOnCancelPolicy(true);
        ServerConnections connections = new ServerConnections(url, choosing, settings, scheduler, null);
        try {
            @Nullable Reads reads = settings.reads() == Reads.WRITABLE ? null : settings.reads();
            return connections.keep(connections.take(
                    connections.caller(reads, settings.stalenessMs(), null, Set.of()),
                    null,
                    ServerConnections.Limits.NONE));
        } finally {
            connections.close(Duration.ZERO);
            scheduler.shutdownNow();
        }
    }
}
