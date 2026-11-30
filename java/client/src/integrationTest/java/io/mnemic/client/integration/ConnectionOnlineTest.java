// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.integration;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.Connection;
import io.mnemic.client.ConnectionException;
import io.mnemic.client.ConnectionOptions;
import io.mnemic.client.Decimals;
import io.mnemic.client.ErrorClass;
import io.mnemic.client.Mnemic;
import io.mnemic.client.Outcome;
import io.mnemic.client.RecordDecoder;
import io.mnemic.client.RecordDecoder.Field;
import io.mnemic.client.RecordDecoder.Kind;
import io.mnemic.client.RequestOutcome;
import io.mnemic.client.Row;
import io.mnemic.client.Rows;
import io.mnemic.client.ServerException;
import io.mnemic.client.ShapeException;
import io.mnemic.client.Statement;
import io.mnemic.client.TlsOptions;
import io.mnemic.client.internal.transport.ConnectionUrl;
import io.mnemic.client.testing.KitValues;
import io.mnemic.client.testing.Servers;
import java.math.BigDecimal;
import java.security.MessageDigest;
import java.security.cert.X509Certificate;
import java.time.Duration;
import java.time.LocalDate;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.time.ZoneOffset;
import java.util.HexFormat;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLException;
import javax.net.ssl.SSLSocket;
import javax.net.ssl.TrustManager;
import javax.net.ssl.X509TrustManager;
import org.junit.jupiter.api.Test;

/**
 * The connection against live servers: sign-in refusals, TLS trusted by the server's certificate fingerprint in the
 * options and the URL, values through the server, and its answers.
 */
class ConnectionOnlineTest {
    @Test
    void aWrongPasswordIsRefusedAsAuthenticationFailed() {
        String url = Servers.withUser(Servers.plain(), "sa", "not-the-password");
        ServerException refused = assertThrows(ServerException.class, () -> Mnemic.connect(url));
        assertEquals(ErrorClass.USER, refused.errorClass());
        assertEquals("AUTHENTICATION_FAILED", refused.code());
    }

    @Test
    void aMissingDatabaseIsRefusedToAUserWhoIsNoAdministrator() {
        String user = Servers.unique("java_user");
        String password = "Pw-" + Servers.RUN + "-a1B2c3";
        try (Connection admin = Servers.admin()) {
            admin.execute(Statement.builder()
                    .text("CREATE USER ")
                    .name(user)
                    .text(" WITH PASSWORD ")
                    .value(password)
                    .build());
        }
        try {
            String url =
                    Servers.withDatabase(Servers.withUser(Servers.plain(), user, password), Servers.unique("nowhere"));
            ServerException refused = assertThrows(ServerException.class, () -> Mnemic.connect(url));
            assertEquals(ErrorClass.USER, refused.errorClass());
            assertEquals("INSUFFICIENT_PRIVILEGE", refused.code());
        } finally {
            try (Connection admin = Servers.admin()) {
                admin.execute(Statement.builder().text("DROP USER ").name(user).build());
            }
        }
    }

    @Test
    void aTlsServerTrustedByItsFingerprintIsReachedAndAnswers() {
        try (Connection connection = Mnemic.connect(Servers.tls(), Servers.byFingerprint())) {
            assertFalse(connection.serverVersion().isBlank());
            assertEquals(0, connection.schemaLevel());
            assertTrue(connection.ping().toNanos() > 0);
            Outcome databases = connection.execute("LIST DATABASE");
            assertEquals(Outcome.Kind.ROWS, databases.kind());
        }
    }

    /** The fingerprint the server's startup log prints trusts it as the URL's {@code ?fingerprint=} too. */
    @Test
    void theUrlsFingerprintTrustsTheTlsServer() {
        try (Connection connection = Mnemic.connect(Servers.tls() + "?fingerprint=" + Servers.fingerprint())) {
            assertTrue(connection.ping().toNanos() > 0);
        }
    }

    @Test
    void aWrongFingerprintRefusesTheServerBeforeAnyFrame() {
        String fingerprint = Servers.fingerprint();
        String wrong = fingerprint.replaceFirst("^.", fingerprint.startsWith("0") ? "1" : "0");
        ConnectionOptions options = ConnectionOptions.builder()
                .tls(TlsOptions.builder().fingerprint(wrong).build())
                .build();
        ConnectionException refused =
                assertThrows(ConnectionException.class, () -> Mnemic.connect(Servers.tls(), options));
        assertEquals(RequestOutcome.NOT_SENT, refused.outcome());
        assertInstanceOf(SSLException.class, refused.getCause());
    }

    /**
     * The SHA-256 of the server's whole certificate, read from its handshake, names one certificate rather than the key
     * its renewals keep, so it is refused.
     */
    @Test
    void theHashOfTheServersWholeCertificateIsRefused() throws Exception {
        String whole = HexFormat.of()
                .withUpperCase()
                .formatHex(MessageDigest.getInstance("SHA-256")
                        .digest(presentedCertificate().getEncoded()));
        ConnectionOptions options = ConnectionOptions.builder()
                .tls(TlsOptions.builder().fingerprint(whole).build())
                .build();
        ConnectionException refused =
                assertThrows(ConnectionException.class, () -> Mnemic.connect(Servers.tls(), options));
        assertEquals(RequestOutcome.NOT_SENT, refused.outcome());
    }

    /** The certificate the TLS server presents, read over a handshake that accepts any. */
    private static X509Certificate presentedCertificate() throws Exception {
        ConnectionUrl url = ConnectionUrl.parse(Servers.tls());
        SSLContext context = SSLContext.getInstance("TLS");
        context.init(null, new TrustManager[] {new AcceptingAny()}, null);
        try (SSLSocket socket = (SSLSocket) context.getSocketFactory().createSocket(url.host(), url.port())) {
            socket.startHandshake();
            return (X509Certificate) socket.getSession().getPeerCertificates()[0];
        }
    }

    /** A trust manager that accepts every certificate, which only reads the one a server presents. */
    private static final class AcceptingAny implements X509TrustManager {
        @Override
        public void checkClientTrusted(X509Certificate[] chain, String authType) {}

        @Override
        public void checkServerTrusted(X509Certificate[] chain, String authType) {}

        @Override
        public X509Certificate[] getAcceptedIssuers() {
            return new X509Certificate[0];
        }
    }

    @Test
    void aSelfSignedServerIsRefusedWithoutAFingerprint() {
        ConnectionException refused = assertThrows(ConnectionException.class, () -> Mnemic.connect(Servers.tls()));
        assertEquals(RequestOutcome.NOT_SENT, refused.outcome());
    }

    @Test
    void valuesComeBackExactlyAsTheyWereBound() {
        String database = Servers.unique("java_values");
        Servers.createDatabase(database);
        try (Connection connection = Servers.database(database)) {
            connection.execute("BEGIN MIGRATION 0");
            connection.execute("CREATE COLLECTION [Java].[Values] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [I8] INT8, "
                    + "[I16] INT16, [I64] INT64, [F32] FLOAT32, [F64] FLOAT64, [Dec] DECIMAL, [Flag] BOOL, [Uid] GUID, "
                    + "[At] DATETIME, [Day] DATEONLY, [Time] TIMEONLY, [Text] STRING, [Data] BYTES, [Vec] VECTOR(3))");
            connection.execute("COMMIT MIGRATION");
            Map<String, Object> values = new LinkedHashMap<>();
            values.put("I8", (byte) -128);
            values.put("I16", (short) 32767);
            values.put("I64", 9_007_199_254_740_993L);
            values.put("F32", 0.1f);
            values.put("F64", -0.0);
            values.put("Dec", Decimals.negativeZero(2));
            values.put("Flag", true);
            values.put("Uid", UUID.fromString("0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13"));
            values.put("At", OffsetDateTime.of(2024, 6, 15, 10, 30, 45, 123_456_700, ZoneOffset.ofHours(14)));
            values.put("Day", LocalDate.of(2024, 2, 29));
            values.put("Time", LocalTime.of(23, 59, 59, 999_999_900));
            values.put("Text", "åäö 日本語 😀 a\u0000b");
            values.put("Data", new byte[] {0, (byte) 0xFF, 0x10});
            values.put("Vec", new float[] {1.5f, -0.25f, 3.4028235e38f});
            Statement.Builder insert = Statement.builder()
                    .text("INSERT INTO [Java].[Values] ([Id]: ")
                    .value(1);
            for (Map.Entry<String, Object> entry : values.entrySet()) {
                insert.text(", ").name(entry.getKey()).text(": ").value(entry.getValue());
            }
            Outcome inserted = connection.execute(insert.text(")").build());
            assertEquals(Outcome.Kind.AFFECTED, inserted.kind());
            assertEquals(1, inserted.affectedCount());
            List<Row> rows = connection
                    .query(
                            "FROM [Java].[Values] WHERE [Id] = @id SELECT "
                                    + String.join(
                                            ", ",
                                            values.keySet().stream()
                                                    .map(key -> "[" + key + "]")
                                                    .toList()),
                            Map.of("id", 1))
                    .toList();
            assertEquals(1, rows.size());
            Row row = rows.get(0);
            for (Map.Entry<String, Object> entry : values.entrySet()) {
                Object expected = entry.getKey().equals("F32") ? 0.1f : entry.getValue();
                assertTrue(
                        KitValues.sameValue(expected, row.get(entry.getKey())),
                        () -> entry.getKey() + ": " + KitValues.describe(row.get(entry.getKey())));
            }
            assertEquals("-0.00", row.get("Dec", BigDecimal.class).toString());
            assertEquals(
                    ZoneOffset.ofHours(14), row.get("At", OffsetDateTime.class).getOffset());
        } finally {
            Servers.dropDatabase(database);
        }
    }

    @Test
    void theBuilderWritesEveryNameAndPlacesValuesInArraysAsTheServerReadsThem() {
        String database = Servers.unique("java_names");
        Servers.createDatabase(database);
        String[] collection = {"Sales [EU]", "a]b"};
        try (Connection connection = Servers.database(database)) {
            connection.execute("BEGIN MIGRATION 0");
            connection.execute(Statement.builder()
                    .text("CREATE COLLECTION ")
                    .name(collection)
                    .text(" WITH SCHEMA (")
                    .name("Id")
                    .text(" INT32 PRIMARY KEY, ")
                    .name("O'Brien")
                    .text(" STRING, ")
                    .name("1st")
                    .text(" INT32, ")
                    .name("Copy")
                    .text(" INT32, ")
                    .name("Tags")
                    .text(" ARRAY STRING)")
                    .build());
            connection.execute("COMMIT MIGRATION");
            connection.execute(Statement.builder()
                    .text("INSERT INTO ")
                    .name(collection)
                    .text(" (")
                    .name("Id")
                    .text(": ")
                    .value(1)
                    .text(", ")
                    .name("O'Brien")
                    .text(": ")
                    .value("x")
                    .text(", ")
                    .name("1st")
                    .text(": ")
                    .value(7)
                    .text(", ")
                    .name("Tags")
                    .text(": [")
                    .value("b")
                    .text(", ")
                    .value("c")
                    .text("])")
                    .build());
            Statement update = Statement.builder()
                    .text("UPDATE ")
                    .name(collection)
                    .text(" SET (")
                    .name("Copy")
                    .text(": ")
                    .name("1st")
                    .text(", ALTER ")
                    .name("Tags")
                    .text(" (APPEND [")
                    .value("d")
                    .text("], INSERT [")
                    .value("a")
                    .text("] AT 0, REPLACE [")
                    .value("C")
                    .text("] AT 2)) WHERE ")
                    .name("Id")
                    .text(" = ")
                    .value(1)
                    .build();
            assertTrue(update.text().contains("SET ([Copy]: ([1st]), ALTER [Tags] (APPEND [@p1]"), update.text());
            assertEquals(1, connection.execute(update).affectedCount());
            List<Row> rows = connection
                    .query(Statement.builder()
                            .text("FROM ")
                            .name(collection)
                            .text(" [t] WHERE [t].")
                            .name("Id")
                            .text(" = ")
                            .value(1)
                            .text(" SELECT [t].")
                            .name("O'Brien")
                            .text(", [t].")
                            .name("Copy")
                            .text(", [t].")
                            .name("Tags")
                            .build())
                    .toList();
            assertEquals("x", rows.get(0).get("O'Brien"));
            assertEquals(7, rows.get(0).get("Copy"));
            assertEquals(List.of("a", "b", "C", "d"), rows.get(0).get("Tags"));
        } finally {
            Servers.dropDatabase(database);
        }
    }

    /**
     * The server names an alias as it is written, so a column can match a record's field only as MQL compares names: the
     * record's decoder takes it, while the row read by name finds only the column of exactly that name; a row of another
     * shape is refused at the first column no field takes, before the field no column fills.
     */
    @Test
    void aRecordTakesAColumnOfItsFieldsNameAsMqlComparesNamesAndARowOnlyTheExactName() {
        record Stock(String sku, int qty) {}
        RecordDecoder<Stock> decoder = RecordDecoder.of(
                "Stock",
                List.of(Field.of("Sku", Kind.STRING), Field.of("Qty", Kind.INT32)),
                values -> new Stock(values.get(0), values.get(1)));
        String database = Servers.unique("java_names");
        Servers.createDatabase(database);
        try (Connection connection = Servers.database(database)) {
            connection.execute("BEGIN MIGRATION 0");
            connection.execute("CREATE COLLECTION [Shop].[Items] WITH SCHEMA "
                    + "([Id] INT32 PRIMARY KEY, [Sku] STRING NOT NULL, [Qty] INT32 NOT NULL)");
            connection.execute("COMMIT MIGRATION");
            connection.execute("INSERT INTO [Shop].[Items] ([Id]: 1, [Sku]: 'A-1', [Qty]: 2)");
            String aliased = "FROM [Shop].[Items] SELECT [Sku] AS [sKU], [qty]";
            Row row = connection.execute(aliased).rows().get(0);
            assertEquals(List.of("sKU", "Qty"), row.columns());
            assertEquals("A-1", row.get("sKU"));
            assertThrows(IllegalArgumentException.class, () -> row.get("Sku"));
            assertThrows(IllegalArgumentException.class, () -> row.get("qty"));
            assertEquals(
                    List.of(new Stock("A-1", 2)), connection.execute(aliased).rows(decoder));
            ShapeException refused = assertThrows(
                    ShapeException.class,
                    () -> connection
                            .execute("FROM [Shop].[Items] SELECT [Qty] AS [Count]")
                            .rows(decoder));
            assertEquals("A row for Stock has the column Count, which the record does not.", refused.getMessage());
        } finally {
            Servers.dropDatabase(database);
        }
    }

    @Test
    void aTransactionReportsItsIdentifierAndTheSessionItsState() {
        String database = Servers.unique("java_tx");
        Servers.createDatabase(database);
        try (Connection connection = Servers.database(database)) {
            Outcome begun = connection.execute("BEGIN TRANSACTION");
            assertTrue(begun.transactionId().isPresent());
            assertTrue(begun.sessionState().holdsTransaction());
            assertTrue(connection.sessionState().holdsTransaction());
            connection.execute("ROLLBACK");
            assertTrue(connection.sessionState().isEmpty());
            connection.execute("SET STATEMENT TIMEOUT '30s'");
            assertTrue(connection.sessionState().holdsSettings());
            connection.reset();
            assertTrue(connection.sessionState().isEmpty());
        } finally {
            Servers.dropDatabase(database);
        }
    }

    @Test
    void aStatementErrorLeavesTheConnectionServing() {
        String database = Servers.unique("java_errors");
        Servers.createDatabase(database);
        try (Connection connection = Servers.database(database)) {
            ServerException refused =
                    assertThrows(ServerException.class, () -> connection.query("FROM [Shop].[Missing]"));
            assertEquals("COLLECTION_NOT_FOUND", refused.code());
            try (Rows rows = connection.query("LIST DATABASE")) {
                assertFalse(rows.columns().isEmpty());
            }
            assertTrue(connection.ping().compareTo(Duration.ZERO) > 0);
        } finally {
            Servers.dropDatabase(database);
        }
    }
}
