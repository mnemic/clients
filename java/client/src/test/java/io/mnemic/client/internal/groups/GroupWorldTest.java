// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.groups;

import org.junit.jupiter.api.Test;

/**
 * The rules in random worlds ({@link GroupWorld}): 30,000 steps from a fixed seed, or as many as {@code MNEMIC_GROUP_STEPS}
 * says from {@code MNEMIC_GROUP_SEED}. A failure names the seed of its world, which alone gives the same world again.
 */
class GroupWorldTest {
    private static final int STEPS_OF_A_WORLD = 200;

    @Test
    void whatMustHoldHoldsInRandomWorlds() {
        long steps = number("MNEMIC_GROUP_STEPS", 30_000);
        long seed = number("MNEMIC_GROUP_SEED", 1);
        for (long taken = 0; taken < steps; taken += STEPS_OF_A_WORLD, seed++) {
            try {
                GroupWorld world = new GroupWorld(seed);
                for (int step = 0; step < STEPS_OF_A_WORLD; step++) {
                    world.step();
                }
                world.mend();
            } catch (AssertionError | RuntimeException failure) {
                throw new AssertionError("World " + seed + ": " + failure.getMessage(), failure);
            }
        }
    }

    private static long number(String variable, long otherwise) {
        String text = System.getenv(variable);
        return text == null || text.isEmpty() ? otherwise : Long.parseLong(text);
    }
}
