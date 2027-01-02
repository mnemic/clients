// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.groups;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.ErrorClass;
import io.mnemic.client.testing.Kit;
import java.math.BigDecimal;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.stream.Stream;
import org.jspecify.annotations.Nullable;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.Arguments;
import org.junit.jupiter.params.provider.MethodSource;

/** The kit's {@code group-rules.json}: every trace of a client with watches, the tables of what is sent again, positions. */
class GroupRulesKitTest {
    private static final Map<String, Object> FILE = Kit.load("group-rules.json");

    static Stream<Arguments> traces() {
        return GroupTraces.withWatches(FILE).stream().map(trace -> Arguments.of(Kit.string(trace, "name"), trace));
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("traces")
    void holdsWhatTheTraceSays(String name, Map<String, Object> trace) {
        List<String> differences = new GroupTraces(trace).play();
        assertTrue(differences.isEmpty(), () -> String.join("\n", differences));
    }

    @Test
    void theTimersAreThoseOfTheKit() {
        Map<String, Object> timers = Kit.object(FILE, "timers");
        GroupTimers standard = GroupTimers.STANDARD;
        Map<String, Long> held = Map.ofEntries(
                Map.entry("heartbeatMs", standard.heartbeatMs()),
                Map.entry("pongMs", standard.pongMs()),
                Map.entry("shortPongMs", standard.shortPongMs()),
                Map.entry("checkMs", standard.checkMs()),
                Map.entry("signInMs", standard.signInMs()),
                Map.entry("checkGapMs", standard.checkGapMs()),
                Map.entry("downFirstMs", standard.downFirstMs()),
                Map.entry("downMostMs", standard.downMostMs()),
                Map.entry("refusedMs", standard.refusedMs()),
                Map.entry("selectMs", standard.selectMs()),
                Map.entry("settleMs", standard.settleMs()),
                Map.entry("latencyWindowMs", standard.latencyWindowMs()),
                Map.entry("staleFloorMs", standard.staleFloorMs()),
                Map.entry("pauseFirstMs", GroupTimers.PAUSE_FIRST_MS),
                Map.entry("pauseMostMs", GroupTimers.PAUSE_MOST_MS),
                Map.entry("attempts", (long) GroupTimers.ATTEMPTS));
        timers.forEach((name, value) -> assertEquals(((BigDecimal) value).longValueExact(), held.get(name), name));
        assertEquals(timers.keySet(), held.keySet());
    }

    @Test
    void readsEveryPosition() {
        for (Map<String, Object> entry : Kit.objects(FILE, "positions")) {
            String text = Kit.string(entry, "text");
            Position position = Position.ofText(text);
            if (Boolean.FALSE.equals(entry.get("valid"))) {
                assertEquals(null, position, text);
            } else {
                assertEquals(GroupTraces.group(Kit.integer(entry, "group")), position.group(), text);
                assertEquals(Kit.string(entry, "value"), Long.toString(position.value()), text);
                assertEquals(Kit.string(entry, "database"), position.database(), text);
                assertEquals(text, position.toString());
            }
        }
    }

    @Test
    void sendsAgainWhatTheTableSays() {
        List<Map<String, Object>> rows = Kit.objects(FILE, "sentAgain");
        int combinations = 0;
        for (SentAgain.Work work : SentAgain.Work.values()) {
            for (SentAgain.Attempt attempt : attempts()) {
                List<Map<String, Object>> fitting =
                        rows.stream().filter(row -> covers(row, work, attempt)).toList();
                assertEquals(1, fitting.size(), work + " " + attempt);
                SentAgain.Next next = SentAgain.after(work, attempt);
                assertEquals(Kit.string(fitting.getFirst(), "next"), camel(next.name()), work + " " + attempt);
                combinations++;
            }
        }
        assertTrue(combinations > 1_000, "every combination: " + combinations);
        List<?> kept = (List<?>) FILE.get("keepsServer");
        for (ErrorClass errorClass : ErrorClass.values()) {
            assertEquals(kept.contains(errorClass.mqlName()), SentAgain.keepsServer(errorClass), errorClass.name());
        }
    }

    @Test
    void settlesAsTheTableSays() {
        for (Map<String, Object> row : Kit.objects(FILE, "settled")) {
            String next = Kit.string(row, "next");
            if (row.containsKey("answer")) {
                assertEquals(
                        next, camel(SentAgain.settled(Kit.string(row, "answer")).name()), row.toString());
            } else if (row.containsKey("refused")) {
                for (Object name : (List<?>) row.get("refused")) {
                    assertEquals(
                            next,
                            camel(SentAgain.settledByRefusal(errorClass((String) name))
                                    .name()),
                            row.toString());
                }
            }
        }
    }

    private static List<SentAgain.Attempt> attempts() {
        List<SentAgain.Attempt> attempts = new ArrayList<>();
        List<@Nullable ErrorClass> classes = new ArrayList<>(List.of(ErrorClass.values()));
        classes.add(null);
        List<@Nullable Boolean> outcomes = new ArrayList<>(List.of(false, true));
        outcomes.add(null);
        for (SentAgain.End end : SentAgain.End.values()) {
            boolean answered = end == SentAgain.End.ANSWERED;
            // Both lists end with null, the only value of an attempt no error answered.
            for (ErrorClass errorClass : answered ? classes : classes.subList(classes.size() - 1, classes.size())) {
                for (Boolean outcome : answered ? outcomes : outcomes.subList(2, 3)) {
                    for (int bits = 0; bits < 8; bits++) {
                        attempts.add(new SentAgain.Attempt(
                                end, errorClass, outcome, (bits & 1) != 0, (bits & 2) != 0, (bits & 4) != 0));
                    }
                }
            }
        }
        return attempts;
    }

    private static boolean covers(Map<String, Object> row, SentAgain.Work work, SentAgain.Attempt attempt) {
        return names(row, "work", camel(work.name()))
                && names(row, "end", camel(attempt.end().name()))
                && names(
                        row,
                        "class",
                        attempt.errorClass() == null
                                ? "unknown"
                                : attempt.errorClass().mqlName())
                && names(row, "outcome", attempt.inDoubt() == null ? null : attempt.inDoubt() ? 1 : 0)
                && names(row, "refusedUser", attempt.refusedUser())
                && names(row, "rows", attempt.rows())
                && names(row, "commitWritten", attempt.commitWritten());
    }

    private static boolean names(Map<String, Object> row, String member, @Nullable Object value) {
        if (!row.containsKey(member)) {
            return true;
        }
        Object held = row.get(member);
        if (held instanceof List<?> all) {
            return all.stream()
                    .anyMatch(one -> one instanceof BigDecimal number
                            ? value instanceof Integer whole && number.intValueExact() == whole
                            : java.util.Objects.equals(one, value));
        }
        return java.util.Objects.equals(held, value);
    }

    private static @Nullable ErrorClass errorClass(String name) {
        return Stream.of(ErrorClass.values())
                .filter(one -> one.mqlName().equals(name))
                .findFirst()
                .orElse(null);
    }

    private static String camel(String name) {
        StringBuilder camel = new StringBuilder();
        for (String word : name.toLowerCase(Locale.ROOT).split("_", -1)) {
            camel.append(camel.isEmpty() ? word : Character.toUpperCase(word.charAt(0)) + word.substring(1));
        }
        return camel.toString();
    }
}
