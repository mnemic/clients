// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.groups;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.testing.Json;
import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.Test;

/** What the random worlds and reading found and no trace of the kit holds, in the kit's form. */
class GroupRulesTest {
    private static void plays(String trace) {
        @SuppressWarnings("unchecked")
        Map<String, Object> read = (Map<String, Object>) Json.parse(trace);
        List<String> differences = new GroupTraces(read).play();
        assertTrue(differences.isEmpty(), () -> String.join("\n", differences));
    }

    @Test
    void aSplitEndsWhenItsServerAnswersForTheGroupAtAnotherAddress() {
        plays("""
                {"given": ["a", "b", "x"], "servers": ["a", "b"], "steps": [
                  {"at": 0, "start": true, "then": {"check": ["a", "b", "x"]}},
                  {"at": 1, "report": {"from": "a", "epoch": 7, "flags": ["writes", "reads"]}, "then": {"writable": "a"}},
                  {"at": 2, "report": {"from": "b", "epoch": 1, "flags": [], "group": 2, "self": null, "servers": []},
                   "then": {"group": "Split", "states": {"b": "Refused"}}},
                  {"at": 3, "report": {"from": "x", "epoch": 7, "flags": ["reads"], "self": "b", "writable": "a"},
                   "then": {"group": "Following", "states": {"b": "Up"}}},
                  {"at": 4, "choose": {"call": 1, "reads": "read-only"}, "then": {"chosen": {"1": "b@x"}}}]}""");
    }

    @Test
    void aStartThatNamedNobodyAtFirstNeverComesBackEither() {
        plays("""
                {"given": ["a", "b"], "servers": ["a", "b"], "steps": [
                  {"at": 0, "start": true},
                  {"at": 1, "report": {"from": "a", "epoch": 7, "flags": ["writes", "reads"]}},
                  {"at": 2, "report": {"from": "b", "epoch": 7, "flags": ["reads"], "writable": "a"}},
                  {"at": 1000, "failed": {"server": "b", "by": "ended"}, "then": {"check": ["b"]}},
                  {"at": 1001, "report": {"from": "b", "epoch": 0, "flags": [], "instance": 2, "self": "b", "revision": 0,
                    "number": 1}},
                  {"at": 2000, "failed": {"server": "b", "by": "ended"}, "then": {"check": ["b"]}},
                  {"at": 2001, "report": {"from": "b", "epoch": 7, "flags": ["reads"], "instance": 3, "writable": "a"},
                   "then": {"states": {"b": "Up"}}},
                  {"at": 2002, "report": {"from": "b", "epoch": 7, "flags": [], "instance": 2, "number": 2},
                   "then": {"changed": false}},
                  {"at": 2003, "choose": {"call": 1, "reads": "read-only"}, "then": {"chosen": {"1": "b"}}}]}""");
    }

    @Test
    void aSuspectServerIsCheckedAtOnceAlsoWhileItsNextWatchWaits() {
        plays("""
                {"given": ["a", "b"], "servers": ["a", "b"], "steps": [
                  {"at": 0, "start": true, "then": {"check": ["a", "b"]}},
                  {"at": 1, "report": {"from": "a", "epoch": 7, "flags": ["writes", "reads", "staleReads"]},
                   "then": {"writable": "a"}},
                  {"at": 2, "report": {"from": "b", "epoch": 7, "flags": ["reads", "staleReads"], "writable": "a"},
                   "then": {}},
                  {"at": 2000, "failed": {"server": "a", "by": "watchEnded"}, "then": {"check": ["a"]}},
                  {"at": 2003, "failed": {"server": "a", "by": "connectBusy"},
                   "then": {"states": {"a": "Up"}, "check": []}},
                  {"at": 2503, "wait": true, "then": {"check": ["a"]}},
                  {"at": 2504, "failed": {"server": "a", "by": "connectBusy"},
                   "then": {"states": {"a": "Up"}, "check": []}},
                  {"at": 3100, "failed": {"server": "a", "by": "ended"},
                   "then": {"states": {"a": "Suspect"}, "check": ["a"], "probe": ["a"]}},
                  {"at": 3101, "failed": {"server": "a", "by": "opening"}, "then": {"states": {"a": "Down"}, "check": []}},
                  {"at": 3601, "wait": true, "then": {"check": ["a"]}}]}""");
    }

    @Test
    void aServerWithoutAGroupIsCheckedUntilItTellsOfTheOneAccepted() {
        plays("""
                {"given": ["a"], "servers": ["a"], "options": {"group": 1}, "steps": [
                  {"at": 0, "start": true},
                  {"at": 0, "choose": {"call": 1}, "then": {"chosen": {"1": "a"}}},
                  {"at": 1, "noReport": {"from": "a"},
                   "then": {"group": "Split", "chosen": {"1": {"error": "SERVERS_NOT_ONE_GROUP"}}}},
                  {"at": 10000, "choose": {"call": 2},
                   "then": {"chosen": {"2": {"error": "SERVERS_NOT_ONE_GROUP"}}, "check": []}},
                  {"at": 10001, "wait": true, "then": {"check": ["a"]}},
                  {"at": 10002, "report": {"from": "a", "epoch": 7, "flags": ["writes", "reads"]},
                   "then": {"group": "Following", "writable": "a", "ping": ["a"]}}]}""");
    }

    @Test
    void theTimersOfAClientThatWorksWithOneServerNeverFire() {
        plays("""
                {"given": ["a"], "servers": ["a"], "steps": [
                  {"at": 0, "start": true},
                  {"at": 0, "choose": {"call": 1}, "then": {"chosen": {"1": "a"}}},
                  {"at": 90000, "wait": true, "then": {"chosen": {}, "check": [], "ping": []}}]}""");
    }

    @Test
    void anUnknownPositionStaysSoForAnAnswerToAStatementOfTheSameMoment() {
        plays("""
                {"given": ["a"], "servers": ["a"], "steps": [
                  {"at": 0, "start": true},
                  {"at": 1, "report": {"from": "a", "epoch": 7, "flags": ["writes", "reads", "staleReads"]}},
                  {"at": 2, "position": {"database": "shop", "lost": true}},
                  {"at": 3, "position": {"database": "shop", "value": 9, "current": true, "sentAt": 2}},
                  {"at": 4, "choose": {"call": 1, "reads": "nearest", "stalenessMs": 5000},
                   "then": {"bounds": {"maxStalenessMs": 0, "minPosition": -1}}},
                  {"at": 5, "position": {"database": "Shop", "value": 9, "current": true, "sentAt": 3}},
                  {"at": 6, "choose": {"call": 2, "reads": "nearest", "stalenessMs": 5000},
                   "then": {"bounds": {"maxStalenessMs": 5000, "minPosition": 9}}}]}""");
    }

    @Test
    void aServerThatCarriesACallOnIsNotAskedBeforeThePauseIsOver() {
        plays("""
                {"given": ["a", "b"], "servers": ["a", "b"], "steps": [
                  {"at": 0, "start": true},
                  {"at": 1, "report": {"from": "a", "epoch": 7, "flags": ["writes", "reads"]}, "then": {"writable": "a"}},
                  {"at": 2, "report": {"from": "b", "epoch": 7, "flags": ["reads"], "writable": "a"}},
                  {"at": 900, "failed": {"server": "a", "by": "ended"}, "then": {"check": ["a"]}},
                  {"at": 901, "failed": {"server": "a", "by": "opening"}, "then": {"states": {"a": "Down"}}},
                  {"at": 902, "choose": {"call": 1}, "then": {"chosen": {"1": {"through": "b"}}}},
                  {"at": 903, "left": {"call": 1}},
                  {"at": 904, "ended": {"call": 1, "next": "changed", "unit": 0.5}, "then": {"pauseMs": 10}},
                  {"at": 904, "choose": {"call": 2, "goesOnFrom": 1}, "then": {"chosen": {"2": "wait"}}},
                  {"at": 913, "wait": true, "then": {"chosen": {}}},
                  {"at": 914, "wait": true, "then": {"chosen": {"2": {"through": "b"}}}}]}""");
    }

    @Test
    void anotherServerCarriesTheCallOnWhileThePauseHoldsForTheFirst() {
        plays("""
                {"given": ["a", "b"], "servers": ["a", "b", "c"], "steps": [
                  {"at": 0, "start": true},
                  {"at": 1, "report": {"from": "a", "epoch": 7, "flags": ["writes", "reads"]}, "then": {"writable": "a"}},
                  {"at": 2, "report": {"from": "b", "epoch": 7, "flags": ["reads"], "writable": "a"}},
                  {"at": 900, "failed": {"server": "a", "by": "ended"}, "then": {"check": ["a"]}},
                  {"at": 901, "failed": {"server": "a", "by": "opening"}, "then": {"states": {"a": "Down"}}},
                  {"at": 902, "choose": {"call": 1}, "then": {"chosen": {"1": {"through": "b"}}}},
                  {"at": 903, "left": {"call": 1}},
                  {"at": 904, "ended": {"call": 1, "next": "changed", "unit": 0.5}, "then": {"pauseMs": 10}},
                  {"at": 904, "choose": {"call": 2, "goesOnFrom": 1}, "then": {"chosen": {"2": "wait"}}},
                  {"at": 905, "report": {"from": "c", "epoch": 7, "flags": ["reads"], "writable": "a"},
                   "then": {"chosen": {"2": {"through": "c"}}}}]}""");
    }

    @Test
    void aPauseGrowsAndIsNeverLongerThanASecond() {
        assertEquals(0, GroupTimers.pauseMs(1, 0));
        assertEquals(19, GroupTimers.pauseMs(1, 0.99));
        assertEquals(39, GroupTimers.pauseMs(2, 0.99));
        assertEquals(990, GroupTimers.pauseMs(40, 0.99));
    }
}
