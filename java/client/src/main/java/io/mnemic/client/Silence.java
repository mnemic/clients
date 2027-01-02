// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

/**
 * How long a server has sent nothing, counted in steps. When the process or its machine stood still, so did the thread that
 * reads, and what waits for it in the socket is no silence of the server's. So no step counts for more than its length, and
 * one that took far longer counts for nothing, which gives the reader the next one to run in. Two such steps in a row are a
 * slow machine and no pause, and the second counts. Its user looks after each {@link #next()} and holds its lock.
 */
final class Silence {
    private static final int STEPS = 10;

    private final long limit;
    private final long step;
    private long last;
    private long counted;
    private boolean stoodStill;

    /**
     * Begins to count.
     *
     * @param limit how long a silence has to last, in nanoseconds
     * @param now the time, in nanoseconds of any origin, as in every call after it
     */
    Silence(long limit, long now) {
        this.limit = limit;
        this.step = Math.max(1, Math.ceilDiv(limit, STEPS));
        this.last = now;
    }

    /** How long to wait before the next look. */
    long next() {
        return Math.clamp(limit - counted, 1, step);
    }

    /**
     * Counts the time since the last look, and says whether the silence has lasted.
     *
     * @param now the time
     * @param lastRead when something last arrived
     * @param reading whether the connection reads; while the application takes no rows it does not, which is no silence
     */
    boolean lasted(long now, long lastRead, boolean reading) {
        long took = Math.max(0, now - last);
        boolean pause = took > 2 * step && !stoodStill;
        if (!reading) {
            counted = 0;
        } else if (lastRead - last >= 0) {
            counted = Math.clamp(now - lastRead, 0, step);
        } else if (!pause) {
            counted += Math.min(took, step);
        }
        stoodStill = pause;
        last = now;
        return counted >= limit;
    }
}
