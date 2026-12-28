// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.groups;

/**
 * The timers and limits of a client that works with several servers, in milliseconds, as the page of several servers names
 * them. Only a test runs by others than {@link #STANDARD}.
 *
 * @param heartbeatMs between two Pings of a watch, and of a connection that awaits an answer
 * @param pongMs how long a Pong may take
 * @param shortPongMs how long a Pong may take from a server that another took over from
 * @param checkMs how long a check has until its Connect is written
 * @param signInMs how long the Connect's answer may take then
 * @param checkGapMs at least between the starts of two checks of one server
 * @param downFirstMs the first wait before a server that is down is checked again
 * @param downMostMs the longest such wait
 * @param refusedMs before a server that refused the client is checked again
 * @param selectMs how long a call waits for a server and its connection
 * @param settleMs how long the client asks what became of a lost commit
 * @param latencyWindowMs how much slower than the fastest a server may be and still be drawn
 * @param staleFloorMs the age of data a read with a staleness always allows
 */
public record GroupTimers(
        long heartbeatMs,
        long pongMs,
        long shortPongMs,
        long checkMs,
        long signInMs,
        long checkGapMs,
        long downFirstMs,
        long downMostMs,
        long refusedMs,
        long selectMs,
        long settleMs,
        long latencyWindowMs,
        long staleFloorMs) {
    /** The timers of the page. */
    public static final GroupTimers STANDARD =
            new GroupTimers(10_000, 5_000, 2_000, 5_000, 30_000, 500, 500, 10_000, 10_000, 15_000, 30_000, 15, 2_000);

    /** The attempts of one piece of work, the first included. */
    public static final int ATTEMPTS = 5;

    /** The longest pause before the second attempt, doubled before each later one. */
    public static final long PAUSE_FIRST_MS = 20;

    /** The longest pause before any attempt. */
    public static final long PAUSE_MOST_MS = 1_000;

    /** The same timers with another time to choose a server and another to settle a lost commit. */
    public GroupTimers with(long select, long settle) {
        return new GroupTimers(
                heartbeatMs,
                pongMs,
                shortPongMs,
                checkMs,
                signInMs,
                checkGapMs,
                downFirstMs,
                downMostMs,
                refusedMs,
                select,
                settle,
                latencyWindowMs,
                staleFloorMs);
    }

    /**
     * How long work pauses before it is sent again.
     *
     * @param attempt the attempt that ended, from 1
     * @param unit a number drawn from 0 up to 1
     */
    public static long pauseMs(int attempt, double unit) {
        long most = Math.min(PAUSE_MOST_MS, PAUSE_FIRST_MS << Math.min(attempt - 1, 30));
        return (long) (unit * most);
    }
}
