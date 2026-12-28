// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;

import org.junit.jupiter.api.Test;

/** When a server counts as silent, by a clock the test sets: a limit of 1,000 is ten steps of 100. */
class SilenceTest {
    private static final int NEVER = -1;

    private long now = 5_000;
    private final Silence silence = new Silence(1_000, now);

    /** Looks once after each step, and says after how many the silence had lasted. */
    private int stepsUntilSilent(int most, long lastRead) {
        for (int step = 1; step <= most; step++) {
            now += silence.next();
            if (silence.lasted(now, lastRead, true)) {
                return step;
            }
        }
        return NEVER;
    }

    @Test
    void aServerThatSendsNothingIsSilentAfterTheWholeLimit() {
        assertEquals(10, stepsUntilSilent(20, 4_000));
        assertEquals(6_000, now);
    }

    @Test
    void aPauseOfTheProcessCountsForNothing() {
        assertEquals(NEVER, stepsUntilSilent(9, 4_000));
        now += 60_000;
        assertFalse(silence.lasted(now, 4_000, true), "the reader had no time to read what came during the pause");
        assertEquals(1, stepsUntilSilent(5, 4_000));
    }

    @Test
    void whatArrivesBeginsTheSilenceAnew() {
        assertEquals(NEVER, stepsUntilSilent(9, 4_000));
        assertEquals(10, stepsUntilSilent(20, now));
    }

    @Test
    void anApplicationThatTakesNoRowsMakesNoServerSilent() {
        assertEquals(NEVER, stepsUntilSilent(9, 4_000));
        now += 100;
        assertFalse(silence.lasted(now, 4_000, false));
        assertEquals(10, stepsUntilSilent(20, 4_000));
    }

    @Test
    void aMachineThatIsAlwaysSlowFindsASilentServerToo() {
        int looks = 0;
        do {
            now += 1_000;
            looks++;
        } while (looks < 100 && !silence.lasted(now, 4_000, true));
        assertEquals(20, looks);
    }
}
