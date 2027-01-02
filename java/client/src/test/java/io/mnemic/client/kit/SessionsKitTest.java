// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.kit;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;

import io.mnemic.client.testing.Kit;
import io.mnemic.client.testing.KitFrames;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.stream.Collectors;
import java.util.stream.Stream;
import org.junit.jupiter.api.Assumptions;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.Arguments;
import org.junit.jupiter.params.provider.MethodSource;
import org.opentest4j.AssertionFailedError;

/**
 * Every scenario of the pinned kit's {@code sessions.json} without a raw step, client and server kinds alike, gated or
 * not, replayed offline through the protocol core: the frames it writes and the outcomes it reaches.
 */
class SessionsKitTest {
    static Stream<Arguments> scenarios() {
        return Kit.objects(Kit.load("sessions.json"), "scenarios").stream()
                .filter(scenario -> !SessionReplay.hasRawStep(scenario) && KitFrames.askedFor(scenario))
                .map(scenario ->
                        Arguments.of(Kit.string(scenario, "kind") + ": " + Kit.string(scenario, "name"), scenario));
    }

    @Test
    void theKitHasScenariosOfBothKinds() {
        Set<Object> kinds = scenarios()
                .map(arguments -> ((Map<?, ?>) arguments.get()[1]).get("kind"))
                .collect(Collectors.toSet());
        assertEquals(Set.of("client", "server"), kinds);
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("scenarios")
    void replaysThroughTheCore(String name, Map<String, Object> scenario) {
        SessionReplay.replay(scenario);
    }

    /** The replay compares what it claims to: a scenario whose last expected outcome is altered fails. */
    @ParameterizedTest(name = "{0}")
    @MethodSource("scenarios")
    void refusesTheScenarioWithAnAlteredOutcome(String name, Map<String, Object> scenario) {
        Map<String, Object> altered = deepCopy(scenario);
        List<Map<String, Object>> steps = Kit.objects(altered, "steps");
        Map<String, Object> last = null;
        for (Map<String, Object> step : steps) {
            if (step.containsKey("expect")) {
                last = step;
            }
        }
        Assumptions.assumeTrue(last != null, "the scenario expects nothing");
        Map<String, Object> expect = Kit.object(last, "expect");
        expect.put("altered", true);
        assertThrows(AssertionFailedError.class, () -> SessionReplay.replay(altered));
    }

    @SuppressWarnings("unchecked")
    private static <T> T deepCopy(T value) {
        if (value instanceof Map<?, ?> map) {
            Map<String, Object> copy = new LinkedHashMap<>();
            map.forEach((key, member) -> copy.put((String) key, deepCopy(member)));
            return (T) copy;
        }
        if (value instanceof List<?> list) {
            List<Object> copy = new ArrayList<>();
            list.forEach(element -> copy.add(deepCopy(element)));
            return (T) copy;
        }
        return value;
    }
}
