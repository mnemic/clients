// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import io.mnemic.client.ErrorClass;
import io.mnemic.client.MqlType;
import io.mnemic.client.SessionParameter;
import io.mnemic.client.SessionState;
import io.mnemic.client.SubscriptionKind;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.Set;
import java.util.UUID;
import java.util.regex.Pattern;
import org.jspecify.annotations.Nullable;

/**
 * The frames of the protocol: the opcodes, the bodies a client builds and the parsers of every server body except the
 * result schema and the row, each of which refuses a body that breaks its layout as {@link Malformed}.
 */
public final class Frames {
    /** Connect, client to server. */
    public static final int CONNECT = 0x60;
    /** ResetSession, client to server. */
    public static final int RESET_SESSION = 0x61;
    /** ConnectWithSessionParameters, client to server. */
    public static final int CONNECT_WITH_SESSION_PARAMETERS = 0x63;
    /** CancelRequest, client to server. */
    public static final int CANCEL_REQUEST = 0x62;
    /** Ping, client to server. */
    public static final int PING = 0x70;
    /** ExecuteMql, client to server. */
    public static final int EXECUTE_MQL = 0xA0;
    /** Pong, server to client. */
    public static final int PONG = 0x71;
    /** ChangeNotification, server to client. */
    public static final int CHANGE_NOTIFICATION = 0x72;
    /** SchemaChanged, server to client. */
    public static final int SCHEMA_CHANGED = 0x73;
    /** PluginNotification, server to client. */
    public static final int PLUGIN_NOTIFICATION = 0x74;
    /** SessionTerminated, server to client. */
    public static final int SESSION_TERMINATED = 0x75;
    /** SubscriptionEnded, server to client. */
    public static final int SUBSCRIPTION_ENDED = 0x76;
    /** SessionEnded, server to client. */
    public static final int SESSION_ENDED = 0x77;
    /** ServerGroup, server to client. */
    public static final int SERVER_GROUP = 0x78;
    /** Ok: Connect-Ok and Reset-Ok, server to client. */
    public static final int OK = 0x80;
    /** Error, server to client. */
    public static final int ERROR = 0x81;
    /** ResultEnd, server to client. */
    public static final int RESULT_END = 0xA2;
    /** MqlOk, server to client. */
    public static final int MQL_OK = 0xA3;
    /** Row, server to client. */
    public static final int ROW = 0xA4;
    /** ResultSchema, server to client. */
    public static final int RESULT_SCHEMA = 0xA5;
    /** StatementAnnotations, server to client. */
    public static final int STATEMENT_ANNOTATIONS = 0xA6;

    /** The only protocol version. */
    public static final int PROTOCOL_VERSION = 1;

    /** The change types a ChangeNotification names, matched with case. */
    public static final Set<String> CHANGE_TYPES = Set.of(
            "Insert",
            "Update",
            "Delete",
            "TemporalEnd",
            "InsertVersion",
            "VersionActivated",
            "VersionExpired",
            "Seal",
            "Unseal");

    private static final Pattern REASON = Pattern.compile("[A-Z][A-Z0-9_]{0,63}");
    private static final Pattern ANNOTATION = Pattern.compile("[a-z_][a-z0-9_]{0,62}\\.[a-z_][a-z0-9_]{0,62}");
    private static final int MAX_ANNOTATIONS = 16;
    private static final int MAX_ANNOTATIONS_BODY = 4_096;
    private static final int MAX_ANNOTATION_TEXT = 256;

    private Frames() {}

    /** A whole frame: the length, which counts the opcode and the body, then the opcode and the body. */
    public static byte[] frame(int opcode, byte[] body) {
        byte[] frame = new byte[5 + body.length];
        Bytes.putI32(frame, 0, body.length + 1);
        frame[4] = (byte) opcode;
        System.arraycopy(body, 0, frame, 5, body.length);
        return frame;
    }

    // Client frames

    /** The opcode of a Connect: one that gives session parameters is a ConnectWithSessionParameters. */
    public static int connectOpcode(ConnectRequest connect) {
        return connect.parameters().isEmpty() ? CONNECT : CONNECT_WITH_SESSION_PARAMETERS;
    }

    /**
     * The body of a Connect, or of a ConnectWithSessionParameters when it gives any.
     *
     * @throws IllegalArgumentException for text strict UTF-8 cannot carry or longer than 65,535 bytes
     */
    public static byte[] connect(long requestId, ConnectRequest connect) {
        WireWriter writer = new WireWriter();
        writer.i32((int) requestId).i16(PROTOCOL_VERSION);
        shortText(writer, connect.dbName(), "The database name");
        shortText(writer, connect.user(), "The user name");
        shortText(writer, connect.password(), "The password");
        if (connect.features() != 0 || !connect.parameters().isEmpty()) {
            // A plain Connect that asks for nothing is the one every client of the 1.0 releases sends.
            writer.i32(connect.features());
        }
        if (!connect.parameters().isEmpty()) {
            writer.i16(connect.parameters().size());
            for (SessionParameter parameter : connect.parameters()) {
                writer.u8(parameter.optional() ? 1 : 0);
                shortText(writer, parameter.name(), "A session parameter's name");
                shortText(writer, parameter.value(), "The value of the session parameter '" + parameter.name() + "'");
            }
        }
        return writer.toByteArray();
    }

    private static void shortText(WireWriter writer, String text, String what) {
        byte[] encoded = Text.encode(text, what);
        if (encoded.length > 0xFFFF) {
            throw new IllegalArgumentException(what + " is " + encoded.length + " bytes; it holds at most 65,535.");
        }
        writer.i16(encoded.length).bytes(encoded);
    }

    /** A ResetSession's body. */
    public static byte[] resetSession(long requestId) {
        return new WireWriter(4).i32((int) requestId).toByteArray();
    }

    /** A CancelRequest's body. */
    public static byte[] cancelRequest(long targetRequestId) {
        return new WireWriter(4).i32((int) targetRequestId).toByteArray();
    }

    /**
     * An ExecuteMql's body.
     *
     * @throws IllegalArgumentException for text strict UTF-8 cannot carry or a parameter that cannot be bound
     */
    public static byte[] executeMql(long requestId, String mql, Map<String, ?> parameters, ExecuteOptions options) {
        byte[] text = Text.encode(mql, "The statement");
        WireWriter writer = new WireWriter(text.length + 16 + 16 * parameters.size());
        writer.i32((int) requestId).u8(options.flags());
        if (options.pageOffset() != null && options.pageLimit() != null) {
            writer.i32(options.pageOffset()).i32(options.pageLimit());
        }
        if (options.txId() != null) {
            writer.guid(options.txId());
        }
        if (options.read() != null) {
            writer.i32((int) options.read().maxStalenessMs()).i64(options.read().minPosition());
        }
        writer.i32(text.length).bytes(text);
        Parameters.writeAll(writer, parameters);
        return writer.toByteArray();
    }

    // Server frames

    /** The request identifier at the start of a correlated body. */
    public static long requestIdOf(byte[] body) {
        if (body.length < 4) {
            throw Malformed.body("An answer is too short to carry a request identifier.");
        }
        return Bytes.i32(body, 0) & 0xFFFF_FFFFL;
    }

    private static SessionState sessionState(WireReader reader, String what) {
        int bits = reader.u8("the session state");
        if (!SessionState.isDefined(bits)) {
            throw Malformed.body(what + " has the session state 0x%02x, which no session holds.".formatted(bits));
        }
        return SessionState.of(bits);
    }

    private static ErrorClass errorClass(WireReader reader, String what) {
        int value = reader.u8("the error class");
        ErrorClass errorClass = ErrorClass.ofWireByte(value);
        if (errorClass == null) {
            throw Malformed.body(what + " has the error class " + value + ", which no class has.");
        }
        return errorClass;
    }

    /**
     * A Connect-Ok, whose layout the Connect it answers decides.
     *
     * @param withReport whether that Connect asked for the server's group, whose report then follows where there is one
     */
    public static Event.ConnectOk connectOk(byte[] body, boolean withReport) {
        WireReader reader = new WireReader(body, "A Connect-Ok");
        long requestId = reader.u32("the request identifier");
        int level = reader.i32("the schema level");
        if (level < 0) {
            throw Malformed.body("A Connect-Ok reports the negative schema level " + level + ".");
        }
        int version = reader.u16("the protocol version");
        if (version != PROTOCOL_VERSION) {
            throw Malformed.body("A Connect-Ok names protocol version " + version + "; this client speaks 1.");
        }
        String serverVersion = reader.textU16("the server version");
        if (Text.isBlank(serverVersion)) {
            throw Malformed.body("A Connect-Ok's server version is blank.");
        }
        ServerReport report = withReport && reader.remaining() > 0 ? ServerReport.read(reader) : null;
        reader.finish();
        return new Event.ConnectOk(requestId, level, version, serverVersion, report);
    }

    /** A ServerGroup: one report. */
    public static Event.ServerGroup serverGroup(byte[] body) {
        return new Event.ServerGroup(ServerReport.of(body));
    }

    /** A Reset-Ok: exactly eight bytes. */
    public static Event.ResetOk resetOk(byte[] body) {
        WireReader reader = new WireReader(body, "A Reset-Ok");
        long requestId = reader.u32("the request identifier");
        int level = reader.i32("the schema level");
        if (level < 0) {
            throw Malformed.body("A Reset-Ok reports the negative schema level " + level + ".");
        }
        reader.finish();
        return new Event.ResetOk(requestId, level);
    }

    /** An MqlOk. */
    public static Event.MqlOk mqlOk(byte[] body) {
        String what = "An MqlOk";
        WireReader reader = new WireReader(body, what);
        long requestId = reader.u32("the request identifier");
        SessionState state = sessionState(reader, what);
        int kind = reader.u8("the result kind");
        if (kind != Event.MqlOk.AFFECTED_COUNT && kind != Event.MqlOk.DONE) {
            throw Malformed.body(what + " has the result kind " + kind + ", which is 1 or 2.");
        }
        long count = reader.i64("the affected count");
        if (count < 0) {
            throw Malformed.body(what + " has the negative affected count " + count + ".");
        }
        if (kind == Event.MqlOk.DONE && count != 0) {
            throw Malformed.body(what + " of kind done carries the count " + count + ".");
        }
        String message = reader.textU16("the message");
        UUID txId = reader.marker("the transaction marker") ? reader.guid("the transaction identifier") : null;
        String subscriptionId = null;
        SubscriptionKind subscriptionKind = null;
        if (reader.marker("the subscription marker")) {
            subscriptionId = reader.subscriptionId("the subscription identifier");
            int kindByte = reader.u8("the subscription kind");
            subscriptionKind = SubscriptionKind.ofWireByte(kindByte);
            if (subscriptionKind == null) {
                throw Malformed.body(what + " has the subscription kind " + kindByte + ", which is 1, 2 or 3.");
            }
        }
        reader.finish();
        return new Event.MqlOk(requestId, state, kind, count, message, txId, subscriptionId, subscriptionKind);
    }

    /** An Error that answers a request which did not ask for its commit's outcome. */
    public static Event.ErrorFrame error(byte[] body) {
        return error(body, false);
    }

    /**
     * An Error, whose layout the request it answers decides.
     *
     * @param withOutcome whether that request asked for its commit's outcome; an Error that ends after its code all the
     *     same is the answer of a server that does not know the flag, or had not read the request
     */
    public static Event.ErrorFrame error(byte[] body, boolean withOutcome) {
        String what = "An Error";
        WireReader reader = new WireReader(body, what);
        long requestId = reader.u32("the request identifier");
        SessionState state = sessionState(reader, what);
        String message = reader.textU16("the message");
        ErrorClass errorClass = errorClass(reader, what);
        String code = reader.code("the code");
        Boolean outcomeUnknown = null;
        UUID txId = null;
        if (withOutcome && reader.remaining() > 0) {
            outcomeUnknown = reader.marker("the outcome");
            if (outcomeUnknown) {
                txId = reader.nonzeroGuid("transaction in doubt");
            }
        }
        reader.finish();
        return new Event.ErrorFrame(requestId, state, message, errorClass, code, outcomeUnknown, txId);
    }

    /** A ResultEnd: exactly 14 bytes. */
    public static Event.ResultEnd resultEnd(byte[] body) {
        String what = "A ResultEnd";
        WireReader reader = new WireReader(body, what);
        long requestId = reader.u32("the request identifier");
        SessionState state = sessionState(reader, what);
        int outcome = reader.u8("the statement outcome");
        if (outcome > 1) {
            throw Malformed.body(what + " has the statement outcome " + outcome + ", which is 0 or 1.");
        }
        long total = reader.i64("the total count");
        if (total < -1) {
            throw Malformed.body(what + " has the total count " + total + "; -1 is the only negative one.");
        }
        reader.finish();
        return new Event.ResultEnd(requestId, state, outcome == 1, total);
    }

    /** A StatementAnnotations: 1 to 16 values, each named once, in at most 4,096 bytes. */
    public static Event.StatementAnnotations statementAnnotations(byte[] body) {
        String what = "A StatementAnnotations";
        if (body.length > MAX_ANNOTATIONS_BODY) {
            throw Malformed.body(what + " of " + body.length + " bytes is longer than " + MAX_ANNOTATIONS_BODY + ".");
        }
        WireReader reader = new WireReader(body, what);
        long requestId = reader.u32("the request identifier");
        int count = reader.u8("the count");
        if (count < 1 || count > MAX_ANNOTATIONS) {
            throw Malformed.body(what + " has " + count + " values, which are 1 to " + MAX_ANNOTATIONS + ".");
        }
        Map<String, Object> values = new LinkedHashMap<>();
        for (int index = 0; index < count; index++) {
            String name = reader.text(reader.u8("a value's name's length"), "a value's name");
            if (!ANNOTATION.matcher(name).matches()) {
                throw Malformed.body(what + " has a value whose name is not a namespace, a dot and a name.");
            }
            if (values.put(name, annotation(reader, what)) != null) {
                throw Malformed.body(what + " names the value '" + name + "' twice.");
            }
        }
        reader.finish();
        return new Event.StatementAnnotations(requestId, Collections.unmodifiableMap(values));
    }

    private static Object annotation(WireReader reader, String what) {
        int tag = reader.u8("a value's tag");
        MqlType type = MqlType.ofParameterTag(tag);
        if (type == MqlType.STRING) {
            int length = reader.i32("a value's length");
            if (length < 0 || length > MAX_ANNOTATION_TEXT) {
                throw Malformed.body(
                        what + " has a text of " + length + " bytes, which holds 0 to " + MAX_ANNOTATION_TEXT + ".");
            }
            return reader.text(length, "a value");
        }
        if (type == MqlType.INT64) {
            return reader.i64("a value");
        }
        if (type == MqlType.BOOL) {
            return reader.marker("a value");
        }
        throw Malformed.body(what + " has a value of the tag " + tag + ", which is no text, INT64 or flag.");
    }

    /** A Pong. */
    public static Event.Pong pong(byte[] body) {
        if (body.length > 64) {
            throw Malformed.body("A Pong of " + body.length + " bytes is longer than the 64 a Pong echoes.");
        }
        return new Event.Pong(body.clone());
    }

    private static Object key(WireReader reader, String what) {
        int tag = reader.u8("a key's tag");
        MqlType type = MqlType.ofParameterTag(tag);
        if (type == null || !type.isKeyType()) {
            throw Malformed.body(what + " has a key of tag " + tag + ", which names no primary-key type.");
        }
        Object key = Parameters.read(reader, tag, what);
        if (key == null) {
            throw Malformed.body(what + " has a NULL key.");
        }
        return key;
    }

    /** A ChangeNotification. */
    public static Event.ChangeNotification changeNotification(byte[] body) {
        String what = "A ChangeNotification";
        WireReader reader = new WireReader(body, what);
        String subscriptionId = reader.subscriptionId("the subscription identifier");
        String collection = reader.textU16("the collection");
        int keyTag = body.length > reader.position() ? body[reader.position()] & 0xFF : -1;
        Object key = key(reader, what);
        String changeType = reader.textU16("the change type");
        if (!CHANGE_TYPES.contains(changeType)) {
            throw Malformed.body(what + " names the change type '" + changeType + "', which is none.");
        }
        long timestamp = reader.i64("the timestamp");
        if (timestamp < 0 || timestamp > Values.MAX_TICKS) {
            throw Malformed.body(what + "'s timestamp " + timestamp + " is outside the DATETIME range.");
        }
        String sourceCollection = null;
        MqlType sourceKeyType = null;
        Object sourceKey = null;
        if (reader.marker("the source marker")) {
            sourceCollection = reader.textU16("the source collection");
            int sourceTag = body.length > reader.position() ? body[reader.position()] & 0xFF : -1;
            sourceKey = key(reader, what);
            sourceKeyType = MqlType.ofParameterTag(sourceTag);
        }
        reader.finish();
        MqlType keyType = MqlType.ofParameterTag(keyTag);
        if (keyType == null) {
            throw Malformed.body(what + " has no key type.");
        }
        return new Event.ChangeNotification(
                subscriptionId,
                collection,
                keyType,
                key,
                changeType,
                timestamp,
                sourceCollection,
                sourceKeyType,
                sourceKey);
    }

    /** A PluginNotification. */
    public static Event.PluginNotification pluginNotification(byte[] body) {
        String what = "A PluginNotification";
        WireReader reader = new WireReader(body, what);
        String subscriptionId = reader.subscriptionId("the subscription identifier");
        UUID pluginId = reader.guid("the plugin identity");
        String channel = reader.textU16("the channel");
        int length = reader.i32("the payload's length");
        if (length < 0) {
            throw Malformed.body(what + " has a payload of negative length.");
        }
        byte[] payload = reader.bytes(length, "the payload");
        reader.finish();
        return new Event.PluginNotification(subscriptionId, pluginId, channel, payload);
    }

    /** A SubscriptionEnded, which carries only {@code User / COLLECTION_NOT_FOUND}. */
    public static Event.SubscriptionEnded subscriptionEnded(byte[] body) {
        String what = "A SubscriptionEnded";
        WireReader reader = new WireReader(body, what);
        String subscriptionId = reader.subscriptionId("the subscription identifier");
        String message = reader.textU16("the message");
        ErrorClass errorClass = errorClass(reader, what);
        String code = reader.code("the code");
        reader.finish();
        if (errorClass != ErrorClass.USER || !code.equals("COLLECTION_NOT_FOUND")) {
            throw Malformed.body(what + " carries " + errorClass.mqlName() + "/" + code
                    + "; it carries only User/COLLECTION_NOT_FOUND.");
        }
        return new Event.SubscriptionEnded(subscriptionId, message, errorClass, code);
    }

    /** A SchemaChanged: exactly four bytes. */
    public static Event.SchemaChanged schemaChanged(byte[] body) {
        WireReader reader = new WireReader(body, "A SchemaChanged");
        int level = reader.i32("the schema level");
        if (level < 0) {
            throw Malformed.body("A SchemaChanged reports the negative schema level " + level + ".");
        }
        reader.finish();
        return new Event.SchemaChanged(level);
    }

    /** A SessionTerminated, which carries only {@code Cancellation / SESSION_TERMINATED}. */
    public static Event.SessionTerminated sessionTerminated(byte[] body) {
        String what = "A SessionTerminated";
        WireReader reader = new WireReader(body, what);
        String message = reader.textU16("the message");
        ErrorClass errorClass = errorClass(reader, what);
        String code = reader.code("the code");
        reader.finish();
        if (errorClass != ErrorClass.CANCELLATION || !code.equals("SESSION_TERMINATED")) {
            throw Malformed.body(what + " carries " + errorClass.mqlName() + "/" + code
                    + "; it carries only Cancellation/SESSION_TERMINATED.");
        }
        return new Event.SessionTerminated(message, errorClass, code);
    }

    /** A SessionEnded, which carries only {@code Transient / SESSION_ENDED}. */
    public static Event.SessionEnded sessionEnded(byte[] body) {
        String what = "A SessionEnded";
        WireReader reader = new WireReader(body, what);
        String reason = reader.text(reader.u8("the reason's length"), "the reason");
        if (!REASON.matcher(reason).matches()) {
            throw Malformed.body(
                    what + "'s reason is not 1 to 64 of the letters A to Z, digits and _ behind a letter.");
        }
        String message = reader.textU16("the message");
        ErrorClass errorClass = errorClass(reader, what);
        String code = reader.code("the code");
        reader.finish();
        if (errorClass != ErrorClass.TRANSIENT || !code.equals("SESSION_ENDED")) {
            throw Malformed.body(what + " carries " + errorClass.mqlName() + "/" + code
                    + "; it carries only Transient/SESSION_ENDED.");
        }
        return new Event.SessionEnded(reason, message, errorClass, code);
    }

    /**
     * What a declared read allows of its data.
     *
     * @param maxStalenessMs the milliseconds the data may be behind, 0 to 3,600,000; 0 asks for current data
     * @param minPosition the position the data must have reached, or -1 for none
     */
    public record ReadBounds(long maxStalenessMs, long minPosition) {
        /** Current data, from no position on. */
        public static final ReadBounds CURRENT = new ReadBounds(0, -1);

        /** Checks what a server takes. */
        public ReadBounds {
            if (maxStalenessMs < 0 || maxStalenessMs > 3_600_000 || minPosition < -1) {
                throw new IllegalArgumentException("A declared read's data is at most an hour behind and has reached a"
                        + " position of 0 or more, or -1 for none.");
            }
        }
    }

    /**
     * The options of an ExecuteMql.
     *
     * @param includeTotalCount whether the ResultEnd carries the total count
     * @param readSources whether the result schema carries the read sources
     * @param pageOffset the first row of the page, with {@code pageLimit}
     * @param pageLimit the rows of the page, with {@code pageOffset}
     * @param reportCommitOutcome whether an Error answering the statement says if its failure left a commit in doubt; a
     *     server of the 1.0 releases refuses the statement as malformed
     * @param txId the transaction the statement commits in on its own, never the all-zero one, so the program knows it
     *     before the commit; a session holding a transaction or a migration refuses the statement and ends that, and a
     *     server of the 1.0 releases refuses it as malformed
     * @param read that the statement only reads, and what it allows of its data; never beside {@code txId}, and only for
     *     a server that told of its group
     */
    public record ExecuteOptions(
            boolean includeTotalCount,
            boolean readSources,
            @Nullable Integer pageOffset,
            @Nullable Integer pageLimit,
            boolean reportCommitOutcome,
            @Nullable UUID txId,
            @Nullable ReadBounds read) {
        /** The flag of a request that asks for its commit's outcome, which decides the layout of an Error answering it. */
        static final int REPORT_COMMIT_OUTCOME = 0x08;

        /** No option. */
        public static final ExecuteOptions NONE = new ExecuteOptions(false, false, null, null);

        /** How the statement is answered, asking nothing about its commit. */
        public ExecuteOptions(
                boolean includeTotalCount,
                boolean readSources,
                @Nullable Integer pageOffset,
                @Nullable Integer pageLimit) {
            this(includeTotalCount, readSources, pageOffset, pageLimit, false, null, null);
        }

        /** How the statement is answered and what is asked about its commit, for a statement that is no declared read. */
        public ExecuteOptions(
                boolean includeTotalCount,
                boolean readSources,
                @Nullable Integer pageOffset,
                @Nullable Integer pageLimit,
                boolean reportCommitOutcome,
                @Nullable UUID txId) {
            this(includeTotalCount, readSources, pageOffset, pageLimit, reportCommitOutcome, txId, null);
        }

        /** Checks the page and the transaction. */
        public ExecuteOptions {
            if ((pageOffset == null) != (pageLimit == null)) {
                throw new IllegalArgumentException("A page has both an offset and a limit.");
            }
            if (pageOffset != null && pageOffset < 0) {
                throw new IllegalArgumentException("A page's offset is 0 or more, not " + pageOffset + ".");
            }
            if (pageLimit != null && pageLimit < 1) {
                throw new IllegalArgumentException("A page's limit is 1 or more, not " + pageLimit + ".");
            }
            if (txId != null && txId.getMostSignificantBits() == 0 && txId.getLeastSignificantBits() == 0) {
                throw new IllegalArgumentException("The transaction a statement names is not the all-zero GUID.");
            }
            if (txId != null && read != null) {
                throw new IllegalArgumentException("A declared read commits nothing, so it names no transaction.");
            }
        }

        /** The flags byte. */
        public int flags() {
            return (includeTotalCount ? 0x01 : 0)
                    | (readSources ? 0x02 : 0)
                    | (pageOffset != null ? 0x04 : 0)
                    | (reportCommitOutcome ? REPORT_COMMIT_OUTCOME : 0)
                    | (txId != null ? 0x10 : 0)
                    | (read != null ? 0x20 : 0);
        }
    }
}
