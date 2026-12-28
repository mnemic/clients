// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.kit;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.fail;

import io.mnemic.client.ConnectionException;
import io.mnemic.client.ProtocolException;
import io.mnemic.client.ServerException;
import io.mnemic.client.internal.protocol.ClientProtocol;
import io.mnemic.client.internal.protocol.Event;
import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.schema.ResultSchema;
import io.mnemic.client.testing.Kit;
import io.mnemic.client.testing.KitFrames;
import io.mnemic.client.testing.KitResults;
import io.mnemic.client.testing.KitValues;
import java.math.BigDecimal;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Objects;
import java.util.UUID;

/**
 * Replays a scenario of the kit's {@code sessions.json} through the protocol core, one {@link ClientProtocol} per
 * connection. Each {@code send} step issues the command its fields describe and compares the frame the core writes;
 * each {@code receive} step feeds the core the bytes; each {@code close} step ends a side. After each step, the outcomes
 * the core's events amount to, by the conformance page's outcome table and the requests page's cancellation table, are
 * compared with the {@code expect} steps that follow it, in any order.
 */
final class SessionReplay {
    /** The send steps of replayed scenarios the client's API never issues: a CancelRequest naming no pending request. */
    static final List<String> NOT_ISSUED = new ArrayList<>();

    private SessionReplay() {}

    static boolean hasRawStep(Map<String, Object> scenario) {
        return Kit.objects(scenario, "steps").stream().anyMatch(step -> Boolean.TRUE.equals(step.get("raw")));
    }

    private static final class Request {
        boolean cancelled;
        ResultSchema schema;

        /** The values of the answer's StatementAnnotations, by name, each its type and its value; none without one. */
        Map<String, Object> annotations;

        final List<Event.DecodedRow> rows = new ArrayList<>();
    }

    private static final class Connection {
        final ClientProtocol core = new ClientProtocol();
        final Map<Long, Request> requests = new HashMap<>();
        boolean closedHere;
        boolean ended;

        /** The identifier of the Connect the core sent on its own in place of a refused one, the next send step. */
        Long repeated;

        boolean send(int opcode, Map<String, Object> fields) {
            long issued;
            switch (opcode) {
                case Frames.CONNECT, Frames.CONNECT_WITH_SESSION_PARAMETERS -> {
                    Long again = repeated;
                    repeated = null;
                    issued = again != null ? again : core.connect(KitFrames.connect(fields));
                }
                case Frames.RESET_SESSION -> issued = core.resetSession();
                case Frames.CANCEL_REQUEST -> {
                    long target = ((BigDecimal) fields.get("targetRequestId")).longValueExact();
                    if (!core.cancel(target)) {
                        // The client never cancels a request that awaits no answer, so its API cannot issue this frame.
                        return false;
                    }
                    requests.get(target).cancelled = true;
                    return true;
                }
                case Frames.PING -> {
                    core.ping(Kit.hex(Kit.string(fields, "payload")));
                    return true;
                }
                case Frames.EXECUTE_MQL ->
                    issued = core.execute(
                            Kit.string(fields, "mql"), KitFrames.parameters(fields), KitFrames.options(fields));
                default -> throw new AssertionError("No client frame " + opcode);
            }
            assertEquals(
                    ((BigDecimal) fields.get("requestId")).longValueExact(),
                    issued,
                    "the core chose another request identifier");
            requests.put(issued, new Request());
            return true;
        }

        List<Map<String, Object>> outcomes(List<Event> events, boolean serverClosed) {
            List<Map<String, Object>> reached = new ArrayList<>();
            for (Event event : events) {
                Map<String, Object> outcome = outcome(event, serverClosed);
                if (outcome != null && event instanceof Event.Answer answer && outcome.containsKey("sessionState")) {
                    Map<String, Object> annotations = requests.get(answer.requestId()).annotations;
                    if (annotations != null) {
                        outcome.put("annotations", annotations);
                    }
                }
                if (outcome != null && !closedHere) {
                    reached.add(outcome);
                }
            }
            return reached;
        }

        private Map<String, Object> outcome(Event event, boolean serverClosed) {
            Map<String, Object> outcome = new LinkedHashMap<>();
            switch (event) {
                case Event.ConnectOk ok -> {
                    outcome.put("answer", ok.requestId());
                    outcome.put("result", "connected");
                    outcome.put("schemaLevel", ok.schemaLevel());
                    outcome.put("serverVersion", ok.serverVersion());
                    if (ok.report() != null) {
                        outcome.put("serverGroup", KitFrames.report(ok.report()));
                    }
                }
                case Event.ResetOk ok -> {
                    outcome.put("answer", ok.requestId());
                    outcome.put("result", "reset");
                    outcome.put("schemaLevel", ok.schemaLevel());
                }
                case Event.SchemaReceived received -> {
                    requests.get(received.requestId()).schema = received.schema();
                    return null;
                }
                case Event.RowReceived received -> {
                    requests.get(received.requestId()).rows.add(received.row());
                    return null;
                }
                case Event.ConnectRepeated again -> {
                    repeated = again.repeatedAs();
                    return null;
                }
                case Event.StatementAnnotations annotated -> {
                    Map<String, Object> annotations = new LinkedHashMap<>();
                    for (Map<String, Object> value : KitFrames.annotations(annotated.values())) {
                        annotations.put(
                                (String) value.get("name"),
                                Map.of("type", value.get("type"), "value", value.get("value")));
                    }
                    requests.get(annotated.requestId()).annotations = annotations;
                    return null;
                }
                case Event.ResultEnd end -> {
                    Request request = requests.get(end.requestId());
                    outcome.put("answer", end.requestId());
                    if (request.cancelled && !end.statementOutcome()) {
                        outcome.put("result", "cancelled");
                        outcome.put("sessionState", end.sessionState().bits());
                        return outcome;
                    }
                    outcome.put("result", "rows");
                    outcome.put("sessionState", end.sessionState().bits());
                    if (end.totalCount() != -1) {
                        outcome.put("totalCount", Long.toString(end.totalCount()));
                    }
                    outcome.put("rows", request);
                }
                case Event.MqlOk ok -> {
                    outcome.put("answer", ok.requestId());
                    outcome.put("result", "ok");
                    outcome.put("sessionState", ok.sessionState().bits());
                    outcome.put("resultKind", ok.resultKind());
                    outcome.put("affectedCount", Long.toString(ok.affectedCount()));
                    if (ok.txId() != null) {
                        outcome.put("txId", ok.txId());
                    }
                    if (ok.subscriptionId() != null) {
                        outcome.put("subscriptionId", ok.subscriptionId());
                        outcome.put(
                                "subscriptionKind",
                                Objects.requireNonNull(ok.subscriptionKind()).wireByte());
                    }
                }
                case Event.ErrorFrame error -> {
                    Request request = requests.get(error.requestId());
                    outcome.put("answer", error.requestId());
                    if (request.cancelled && error.answersCancellation()) {
                        outcome.put("result", "cancelled");
                        outcome.put("sessionState", error.sessionState().bits());
                        return outcome;
                    }
                    outcome.put("result", "error");
                    outcome.put("sessionState", error.sessionState().bits());
                    outcome.put("errorClass", error.errorClass().wireByte());
                    outcome.put("code", error.code());
                }
                case Event.RequestFailed failed -> {
                    outcome.put("answer", failed.requestId());
                    if (failed.error() instanceof ServerException server) {
                        outcome.put("result", "error");
                        outcome.put("errorClass", server.errorClass().wireByte());
                        outcome.put("code", server.code());
                    } else {
                        outcome.put("result", "unknown");
                    }
                }
                case Event.Pong pong -> outcome.put("pong", Kit.hex(pong.echo()));
                case Event.ChangeNotification notification -> {
                    outcome.put("pushed", "ChangeNotification");
                    outcome.put("subscriptionId", notification.subscriptionId());
                    outcome.put("collection", notification.collection());
                    outcome.put("key", new KitFrames.Key(notification.keyType().name(), notification.key()));
                    outcome.put("changeType", notification.changeType());
                    outcome.put("timestamp", Long.toString(notification.timestamp()));
                    outcome.put("sourceCollection", notification.sourceCollection());
                    Object sourceKey = notification.sourceKey();
                    outcome.put(
                            "sourceKey",
                            sourceKey == null
                                    ? null
                                    : new KitFrames.Key(
                                            Objects.requireNonNull(notification.sourceKeyType())
                                                    .name(),
                                            sourceKey));
                }
                case Event.PluginNotification plugin -> {
                    outcome.put("pushed", "PluginNotification");
                    outcome.put("subscriptionId", plugin.subscriptionId());
                    outcome.put("pluginId", plugin.pluginId().toString());
                    outcome.put("channel", plugin.channel());
                    outcome.put("payload", Kit.hex(plugin.payload()));
                }
                case Event.SubscriptionEnded ended -> {
                    outcome.put("pushed", "SubscriptionEnded");
                    outcome.put("subscriptionId", ended.subscriptionId());
                    outcome.put("errorClass", ended.errorClass().wireByte());
                    outcome.put("code", ended.code());
                }
                case Event.SchemaChanged changed -> {
                    outcome.put("pushed", "SchemaChanged");
                    outcome.put("schemaLevel", changed.schemaLevel());
                }
                case Event.ServerGroup told -> {
                    outcome.put("pushed", "ServerGroup");
                    outcome.putAll(KitFrames.report(told.report()));
                }
                case Event.SessionTerminated terminated -> {
                    ended = true;
                    outcome.put("terminated", true);
                    outcome.put("errorClass", terminated.errorClass().wireByte());
                    outcome.put("code", terminated.code());
                }
                case Event.SessionEnded sessionEnded -> {
                    ended = true;
                    outcome.put("terminated", true);
                    outcome.put("errorClass", sessionEnded.errorClass().wireByte());
                    outcome.put("code", sessionEnded.code());
                    outcome.put("reason", sessionEnded.reason());
                }
                case Event.ConnectionClosed closed -> {
                    if (closed.error() instanceof ProtocolException fault) {
                        ended = true;
                        outcome.put("fault", fault.category().name().toLowerCase(Locale.ROOT));
                        return outcome;
                    }
                    if (serverClosed && closed.error() instanceof ConnectionException && !ended) {
                        ended = true;
                        outcome.put("closed", true);
                        return outcome;
                    }
                    if (!serverClosed && closed.error() instanceof ConnectionException && !ended) {
                        // The client closed its side on its own, as after a ResetSession that failed.
                        ended = true;
                        outcome.put("closes", true);
                        return outcome;
                    }
                    return null;
                }
                case Event.RouteClosed ignored -> {
                    return null;
                }
            }
            return outcome;
        }
    }

    @SuppressWarnings("unchecked")
    private static boolean matches(Map<String, Object> expected, Map<String, Object> actual) {
        if (!expected.keySet().equals(actual.keySet())) {
            return false;
        }
        for (Map.Entry<String, Object> member : expected.entrySet()) {
            Object want = member.getValue();
            Object got = actual.get(member.getKey());
            boolean same = switch (member.getKey()) {
                case "rows" -> {
                    Request request = (Request) got;
                    List<Map<String, Object>> rows = (List<Map<String, Object>>) want;
                    if (request.schema == null || rows.size() != request.rows.size()) {
                        yield false;
                    }
                    for (int index = 0; index < rows.size(); index++) {
                        if (!KitResults.rowDifferences(request.schema, rows.get(index), request.rows.get(index))
                                .isEmpty()) {
                            yield false;
                        }
                    }
                    yield true;
                }
                case "key", "sourceKey" -> {
                    if (want == null || got == null) {
                        yield want == null && got == null;
                    }
                    Map<String, Object> wanted = (Map<String, Object>) want;
                    KitFrames.Key key = (KitFrames.Key) got;
                    yield wanted.get("type").equals(key.type())
                            && KitValues.same(key.type(), wanted.get("value"), key.value());
                }
                case "txId" -> UUID.fromString((String) want).equals(got);
                default -> {
                    if (want instanceof BigDecimal number && got instanceof Number value) {
                        yield number.compareTo(new BigDecimal(value.toString())) == 0;
                    }
                    yield Objects.equals(want, got);
                }
            };
            if (!same) {
                return false;
            }
        }
        return true;
    }

    private static void compare(
            String scenario, int step, List<Map<String, Object>> expected, List<Map<String, Object>> reached) {
        List<Map<String, Object>> remaining = new ArrayList<>(reached);
        for (Map<String, Object> want : expected) {
            int found = -1;
            for (int index = 0; index < remaining.size(); index++) {
                if (matches(want, remaining.get(index))) {
                    found = index;
                    break;
                }
            }
            if (found < 0) {
                fail(scenario + ", step " + step + ": " + want + " was not reached; reached " + reached);
            }
            remaining.remove(found);
        }
        if (!remaining.isEmpty()) {
            fail(scenario + ", step " + step + ": reached " + remaining + " besides " + expected);
        }
    }

    /** Replays one scenario without raw steps through the core, asserting every frame written and every outcome. */
    static void replay(Map<String, Object> scenario) {
        String name = Kit.string(scenario, "name");
        Map<Integer, Connection> connections = new HashMap<>();
        List<Map<String, Object>> steps = Kit.objects(scenario, "steps");
        int index = 0;
        while (index < steps.size()) {
            Map<String, Object> step = steps.get(index);
            int number = step.containsKey("connection") ? Kit.integer(step, "connection") : 1;
            Connection connection = connections.computeIfAbsent(number, ignored -> new Connection());
            List<Event> events = List.of();
            boolean serverClosed = false;
            if (step.containsKey("send")) {
                Map<String, Object> send = Kit.object(step, "send");
                boolean issued = connection.send(Kit.integer(send, "opcode"), Kit.object(send, "fields"));
                String written = Kit.hex(connection.core.dataToSend());
                assertEquals(
                        issued ? Kit.string(send, "frame") : "", written, name + ", step " + index + ": the frame");
                if (!issued) {
                    NOT_ISSUED.add(name + " step " + index);
                }
            } else if (step.containsKey("receive")) {
                Map<String, Object> receive = Kit.object(step, "receive");
                String bytes =
                        receive.containsKey("frame") ? Kit.string(receive, "frame") : Kit.string(receive, "bytes");
                events = connection.core.receiveData(Kit.hex(bytes));
            } else if (step.containsKey("close")) {
                if ("client".equals(step.get("close"))) {
                    connection.closedHere = true;
                    events = connection.core.close();
                } else {
                    serverClosed = true;
                    events = connection.core.receiveEof();
                }
            } else {
                fail(name + ", step " + index + ": an expect step without a step before it");
            }
            List<Map<String, Object>> reached = connection.outcomes(events, serverClosed);
            int stepIndex = index;
            List<Map<String, Object>> expected = new ArrayList<>();
            index++;
            while (index < steps.size() && steps.get(index).containsKey("expect")) {
                expected.add(Kit.object(steps.get(index), "expect"));
                index++;
            }
            compare(name, stepIndex, expected, reached);
        }
    }
}
