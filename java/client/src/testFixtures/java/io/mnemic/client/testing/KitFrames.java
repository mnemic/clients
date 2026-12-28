// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.testing;

import io.mnemic.client.SessionParameter;
import io.mnemic.client.internal.protocol.ConnectRequest;
import io.mnemic.client.internal.protocol.Event;
import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.internal.protocol.ServerReport;
import java.math.BigDecimal;
import java.util.ArrayList;
import java.util.HexFormat;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Objects;
import java.util.UUID;

/**
 * Frames in the kit's shape: the bodies a client builds from a frame's {@code fields}, and the comparison of a server
 * body the client parsed with the kit's {@code fields}. The kit's field names meet the client's here, in one place.
 */
public final class KitFrames {
    private KitFrames() {}

    /** The {@code answers} of an Error entry whose request asked for its commit's outcome. */
    private static final String ANSWERS_OUTCOME = "ExecuteMql with flag 0x08";

    private static final Map<String, Integer> FEATURES = Map.of(
            "StatementDrained", ConnectRequest.STATEMENT_DRAINED,
            "SessionEnded", ConnectRequest.SESSION_ENDED,
            "LostTransactionRefusal", ConnectRequest.LOST_TRANSACTION_REFUSAL,
            "StatementAnnotations", ConnectRequest.STATEMENT_ANNOTATIONS,
            "ServerGroup", ConnectRequest.SERVER_GROUP);

    /**
     * Whether the client asks for every feature an entry or a scenario {@code requires}; a name it does not know is one it
     * does not ask for, whose entry a client passes over (the conformance page).
     */
    public static boolean askedFor(Map<String, Object> entry) {
        List<?> requires = (List<?>) entry.getOrDefault("requires", List.of());
        return requires.stream().allMatch(name -> (FEATURES.getOrDefault(name, 0) & ConnectRequest.FEATURES_READ) != 0);
    }

    private static boolean asks(Map<String, Object> entry, String feature) {
        return ((List<?>) entry.getOrDefault("requires", List.of())).contains(feature);
    }

    /** The fields whose presence decides an entry's layout, by the request the entry says it answers. */
    public static Map<String, Object> layout(Map<String, Object> entry) {
        Object answers = entry.get("answers");
        return "Connect".equals(answers)
                ? asks(entry, "ServerGroup")
                        ? Map.of("protocolVersion", 1, "serverGroup", Map.of())
                        : Map.of("protocolVersion", 1)
                : ANSWERS_OUTCOME.equals(answers) ? Map.of("outcome", 1) : Map.of();
    }

    /** What a Connect's kit fields ask for and give, its session parameters in another order, since the client orders them. */
    public static ConnectRequest connect(Map<String, Object> fields) {
        List<SessionParameter> parameters = new ArrayList<>();
        if (fields.containsKey("parameters")) {
            for (Map<String, Object> parameter : Kit.objects(fields, "parameters")) {
                parameters.add(
                        0,
                        new SessionParameter(
                                Kit.string(parameter, "name"),
                                Kit.string(parameter, "value"),
                                Kit.integer(parameter, "flags") == 1));
            }
        }
        return new ConnectRequest(
                Kit.string(fields, "dbName"),
                Kit.string(fields, "user"),
                Kit.string(fields, "password"),
                fields.containsKey("features") ? (int) ((BigDecimal) fields.get("features")).longValueExact() : 0,
                parameters);
    }

    /** The request options an ExecuteMql's kit fields name. */
    public static Frames.ExecuteOptions options(Map<String, Object> fields) {
        Object offset = fields.get("pageOffset");
        Object limit = fields.get("pageLimit");
        return new Frames.ExecuteOptions(
                (Boolean) fields.getOrDefault("includeTotalCount", false),
                (Boolean) fields.getOrDefault("readSources", false),
                offset == null ? null : ((BigDecimal) offset).intValueExact(),
                limit == null ? null : ((BigDecimal) limit).intValueExact(),
                fields.containsKey("flags") && (Kit.integer(fields, "flags") & 0x08) != 0,
                fields.get("txId") == null ? null : UUID.fromString(Kit.string(fields, "txId")),
                fields.containsKey("maxStalenessMs")
                        ? new Frames.ReadBounds(
                                ((BigDecimal) fields.get("maxStalenessMs")).longValueExact(),
                                Long.parseLong(Kit.string(fields, "minPosition")))
                        : null);
    }

    /** The parameters an ExecuteMql's kit fields name, each as the Java value that binds with its tag. */
    public static Map<String, Object> parameters(Map<String, Object> fields) {
        Map<String, Object> parameters = new LinkedHashMap<>();
        for (Map<String, Object> parameter : Kit.objects(fields, "parameters")) {
            parameters.put(
                    Kit.string(parameter, "name"),
                    KitValues.fromKit(Kit.string(parameter, "type"), parameter.get("value")));
        }
        return parameters;
    }

    /** The body a client builds for a client frame from its kit fields. */
    public static byte[] build(int opcode, Map<String, Object> fields) {
        return switch (opcode) {
            case Frames.CONNECT, Frames.CONNECT_WITH_SESSION_PARAMETERS -> {
                ConnectRequest connect = connect(fields);
                if (Frames.connectOpcode(connect) != opcode) {
                    throw new AssertionError("The client sends another Connect than 0x" + Integer.toHexString(opcode));
                }
                yield Frames.connect(requestId(fields), connect);
            }
            case Frames.RESET_SESSION -> Frames.resetSession(requestId(fields));
            case Frames.CANCEL_REQUEST ->
                Frames.cancelRequest(((BigDecimal) fields.get("targetRequestId")).longValueExact());
            case Frames.PING -> Kit.hex(Kit.string(fields, "payload"));
            case Frames.EXECUTE_MQL ->
                Frames.executeMql(requestId(fields), Kit.string(fields, "mql"), parameters(fields), options(fields));
            default -> throw new IllegalArgumentException("No client frame 0x" + Integer.toHexString(opcode));
        };
    }

    private static long requestId(Map<String, Object> fields) {
        return ((BigDecimal) fields.get("requestId")).longValueExact();
    }

    /** The values of a StatementAnnotations as the kit's frames list them: each its name, its type and its value. */
    public static List<Map<String, Object>> annotations(Map<String, Object> values) {
        List<Map<String, Object>> annotations = new ArrayList<>();
        values.forEach((name, value) -> annotations.add(Map.of(
                "name",
                name,
                "type",
                value instanceof String ? "STRING" : value instanceof Long ? "INT64" : "BOOL",
                "value",
                value instanceof Long number ? number.toString() : value)));
        return annotations;
    }

    /** A parsed server frame's fields, named and formed as the kit's {@code fields}. */
    public static Map<String, Object> fieldsOf(int opcode, byte[] payload, Map<String, Object> expected) {
        Map<String, Object> fields = new LinkedHashMap<>();
        switch (opcode) {
            case Frames.OK -> {
                if (expected.containsKey("protocolVersion")) {
                    Event.ConnectOk ok = Frames.connectOk(payload, expected.containsKey("serverGroup"));
                    fields.put("requestId", ok.requestId());
                    fields.put("schemaLevel", ok.schemaLevel());
                    fields.put("protocolVersion", ok.protocolVersion());
                    fields.put("serverVersion", ok.serverVersion());
                    if (ok.report() != null) {
                        fields.put("serverGroup", report(ok.report()));
                    }
                } else {
                    Event.ResetOk ok = Frames.resetOk(payload);
                    fields.put("requestId", ok.requestId());
                    fields.put("schemaLevel", ok.schemaLevel());
                }
            }
            case Frames.MQL_OK -> {
                Event.MqlOk ok = Frames.mqlOk(payload);
                fields.put("requestId", ok.requestId());
                fields.put("sessionState", ok.sessionState().bits());
                fields.put("resultKind", ok.resultKind());
                fields.put("affectedCount", Long.toString(ok.affectedCount()));
                fields.put("message", ok.message());
                fields.put("txId", Objects.toString(ok.txId(), null));
                fields.put("subscriptionId", ok.subscriptionId());
                fields.put(
                        "subscriptionKind",
                        ok.subscriptionKind() == null
                                ? null
                                : ok.subscriptionKind().wireByte());
            }
            case Frames.RESULT_END -> {
                Event.ResultEnd end = Frames.resultEnd(payload);
                fields.put("requestId", end.requestId());
                fields.put("sessionState", end.sessionState().bits());
                fields.put("statementOutcome", end.statementOutcome());
                fields.put("totalCount", Long.toString(end.totalCount()));
            }
            case Frames.ERROR -> {
                Event.ErrorFrame error = Frames.error(payload, expected.containsKey("outcome"));
                fields.put("requestId", error.requestId());
                fields.put("sessionState", error.sessionState().bits());
                fields.put("message", error.message());
                fields.put("errorClass", error.errorClass().wireByte());
                fields.put("code", error.code());
                if (error.outcomeUnknown() != null) {
                    fields.put("outcome", error.outcomeUnknown() ? 1 : 0);
                    fields.put("txId", Objects.toString(error.txId(), null));
                }
            }
            case Frames.STATEMENT_ANNOTATIONS -> {
                Event.StatementAnnotations annotated = Frames.statementAnnotations(payload);
                fields.put("requestId", annotated.requestId());
                fields.put("annotations", annotations(annotated.values()));
            }
            case Frames.PONG -> fields.put("echo", Kit.hex(Frames.pong(payload).echo()));
            case Frames.CHANGE_NOTIFICATION -> {
                Event.ChangeNotification notification = Frames.changeNotification(payload);
                fields.put("subscriptionId", notification.subscriptionId());
                fields.put("collection", notification.collection());
                fields.put("key", new Key(notification.keyType().name(), notification.key()));
                fields.put("changeType", notification.changeType());
                fields.put("timestamp", Long.toString(notification.timestamp()));
                fields.put("sourceCollection", notification.sourceCollection());
                Object sourceKey = notification.sourceKey();
                fields.put(
                        "sourceKey",
                        sourceKey == null
                                ? null
                                : new Key(
                                        Objects.requireNonNull(notification.sourceKeyType())
                                                .name(),
                                        sourceKey));
            }
            case Frames.SCHEMA_CHANGED ->
                fields.put("schemaLevel", Frames.schemaChanged(payload).schemaLevel());
            case Frames.PLUGIN_NOTIFICATION -> {
                Event.PluginNotification plugin = Frames.pluginNotification(payload);
                fields.put("subscriptionId", plugin.subscriptionId());
                fields.put("pluginId", plugin.pluginId().toString());
                fields.put("channel", plugin.channel());
                fields.put("payload", Kit.hex(plugin.payload()));
            }
            case Frames.SUBSCRIPTION_ENDED -> {
                Event.SubscriptionEnded ended = Frames.subscriptionEnded(payload);
                fields.put("subscriptionId", ended.subscriptionId());
                fields.put("message", ended.message());
                fields.put("errorClass", ended.errorClass().wireByte());
                fields.put("code", ended.code());
            }
            case Frames.SESSION_TERMINATED -> {
                Event.SessionTerminated terminated = Frames.sessionTerminated(payload);
                fields.put("message", terminated.message());
                fields.put("errorClass", terminated.errorClass().wireByte());
                fields.put("code", terminated.code());
            }
            case Frames.SESSION_ENDED -> {
                Event.SessionEnded ended = Frames.sessionEnded(payload);
                fields.put("reason", ended.reason());
                fields.put("message", ended.message());
                fields.put("errorClass", ended.errorClass().wireByte());
                fields.put("code", ended.code());
            }
            case Frames.RESULT_SCHEMA -> {
                fields.put("requestId", Frames.requestIdOf(payload));
                fields.put("schema", Kit.hex(java.util.Arrays.copyOfRange(payload, 4, payload.length)));
            }
            case Frames.ROW -> {
                fields.put("requestId", Frames.requestIdOf(payload));
                fields.put("row", Kit.hex(java.util.Arrays.copyOfRange(payload, 4, payload.length)));
            }
            case Frames.SERVER_GROUP ->
                fields.putAll(report(Frames.serverGroup(payload).report()));
            default -> throw new IllegalArgumentException("No server frame 0x" + Integer.toHexString(opcode));
        }
        return fields;
    }

    /** A server group's report as the kit's fields hold one. */
    public static Map<String, Object> report(ServerReport report) {
        Map<String, Object> fields = new LinkedHashMap<>();
        fields.put("groupId", report.groupId().toString());
        fields.put("instance", HexFormat.of().toHexDigits(Long.reverseBytes(report.instance())));
        fields.put("number", Long.toString(report.number()));
        fields.put("epoch", Long.toString(report.epoch()));
        fields.put("revision", report.revision().toString());
        fields.put("flags", BigDecimal.valueOf(report.flags()));
        fields.put("stalenessMs", BigDecimal.valueOf(report.stalenessMs()));
        fields.put("reason", report.reason());
        fields.put("self", BigDecimal.valueOf(report.self()));
        fields.put("writable", BigDecimal.valueOf(report.writable()));
        List<Object> servers = new ArrayList<>();
        for (ServerReport.Server server : report.servers()) {
            Map<String, Object> listed = new LinkedHashMap<>();
            listed.put("id", server.id());
            listed.put("host", server.address().host());
            listed.put("port", BigDecimal.valueOf(server.address().port()));
            listed.put(
                    "fingerprint",
                    server.fingerprint() == null ? null : server.fingerprint().toLowerCase(Locale.ROOT));
            servers.add(listed);
        }
        fields.put("servers", servers);
        return fields;
    }

    /** A change notification's key, its type's name and its value. */
    public record Key(String type, Object value) {}

    /**
     * The differences between a parsed server frame and the kit's fields, empty when they match.
     *
     * @param pointer the JSON Pointer of the kit's {@code fields}, for binding the values a server chooses
     */
    @SuppressWarnings("unchecked")
    public static List<String> differences(
            int opcode, byte[] payload, Map<String, Object> expected, String pointer, Varies varies) {
        Map<String, Object> actual = fieldsOf(opcode, payload, expected);
        List<String> differences = new ArrayList<>();
        if (!actual.keySet().equals(expected.keySet())) {
            differences.add(pointer + ": fields " + actual.keySet() + " where the kit has " + expected.keySet());
            return differences;
        }
        for (Map.Entry<String, Object> member : expected.entrySet()) {
            String name = member.getKey();
            Object want = member.getValue();
            Object got = actual.get(name);
            String at = pointer + "/" + name;
            boolean same;
            if (got instanceof Key key) {
                Map<String, Object> wanted = (Map<String, Object>) want;
                same = wanted != null
                        && wanted.get("type").equals(key.type())
                        && (varies.varies(at)
                                ? varies.same(at, wanted.get("value"), key.value())
                                : KitValues.same(key.type(), wanted.get("value"), key.value()));
            } else if (want instanceof BigDecimal number && got instanceof Number value) {
                same = varies.varies(at)
                        ? varies.same(at, number, value.longValue())
                        : number.compareTo(new BigDecimal(value.toString())) == 0;
            } else {
                same = varies.same(at, want, got);
            }
            if (!same) {
                differences.add(at + ": " + KitValues.describe(got) + " where the kit says " + want);
            }
        }
        return differences;
    }
}
