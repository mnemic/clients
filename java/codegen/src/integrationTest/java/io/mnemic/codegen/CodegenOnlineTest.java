// SPDX-License-Identifier: Apache-2.0
package io.mnemic.codegen;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.CollectionDescriptor;
import io.mnemic.client.Connection;
import io.mnemic.client.Mnemic;
import io.mnemic.client.MqlNames;
import io.mnemic.client.ShapeException;
import io.mnemic.client.Statement;
import io.mnemic.client.testing.Kit;
import io.mnemic.client.testing.Servers;
import io.mnemic.codegen.golden.Golden;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.PrintStream;
import java.math.BigDecimal;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.LocalDate;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.TestInstance;
import org.junit.jupiter.api.io.TempDir;

/**
 * The generator against a live server, on the catalog every client's generator is tested on: the kit's setup, then a
 * migration with enums, named types, subtypes and odd names. The catalog it reads is the recorded one, the file it
 * generates the golden file but for its first line, and the golden records decode the server's rows.
 */
@TestInstance(TestInstance.Lifecycle.PER_CLASS)
class CodegenOnlineTest {
    private final String database = Servers.unique("java_codegen");

    /** The kit's setup, then the golden migration at the next level, as every client's generator test runs it. */
    @SuppressWarnings("unchecked")
    static List<String> goldenSetup() {
        List<String> setup = new ArrayList<>((List<String>) Kit.get(Kit.load("results.json"), "setup"));
        int next = 0;
        for (String statement : setup) {
            if (statement.startsWith("BEGIN MIGRATION ")) {
                next = Math.max(
                        next,
                        Integer.parseInt(statement
                                        .substring("BEGIN MIGRATION ".length())
                                        .strip())
                                + 1);
            }
        }
        setup.addAll(List.of(
                "BEGIN MIGRATION " + next,
                "CREATE ENUM [Billing].[Status] (INT32) VALUES (1 = 'Pending', 2 = 'Paid', 3 = 'It''s refunded')",
                "CREATE ENUM [Big] (INT64) VALUES (9007199254740993 = 'Huge', -1 = 'Minus')",
                "CREATE ENUM [Billing].[Kind] (GUID) VALUES ('550e8400-e29b-41d4-a716-446655440000' = 'Card', "
                        + "'6ba7b810-9dad-11d1-80b4-00c04fd430c8' = 'Invoice')",
                "CREATE TYPE [Billing].[Money] AS ([Amount] DECIMAL NOT NULL, [Currency] STRING NOT NULL) "
                        + "WITH CHECK ([Amount] >= 0)",
                "CREATE TYPE [Billing].[Priced] EXTENDS [Billing].[Money] AS ([Sku] STRING, [Kind] [Billing].[Kind])",
                String.join(
                        " ",
                        "CREATE COLLECTION [Billing].[Invoices] WITH SCHEMA (",
                        "[Id] GUID PRIMARY KEY, [Status] [Billing].[Status] NOT NULL, [Statuses] ARRAY [Billing].[Status],",
                        "[Big] [Big], [Total] [Billing].[Money] NOT NULL, [Lines] ARRAY [Billing].[Priced],",
                        "[Grid] ARRAY ARRAY OBJECT ([X] INT32 NOT NULL),",
                        "[Part] OBJECT ([Power] INT32) WITH SUBTYPE [solar] ([Efficiency] DECIMAL)",
                        "WITH SUBTYPE [wind] ([Blades] INT32),",
                        "[Parts] ARRAY OBJECT ([Power] INT32) WITH SUBTYPE [battery] ([Capacity] INT32 NOT NULL),",
                        "[Doubled] INT64 AS ([Big] * 2), [Note] STRING DEFAULT 'none', [Pins] ARRAY INT64 PINNED "
                                + "REFERENCES [Kit].[Customers],",
                        "[Customer] INT64 REFERENCES [Kit].[Customers], [Embedding] VECTOR(4), [Day] DATEONLY, [At] "
                                + "TIMEONLY,",
                        "[Flag] BOOL NOT NULL DEFAULT FALSE)"),
                "CREATE COLLECTION [Billing].[Payments] WITH SCHEMA ([Id] INT64 PRIMARY KEY, [Amount] [Billing].[Money] "
                        + "NOT NULL) WITH SUBTYPE [card] ([Last4] STRING NOT NULL) WITH SUBTYPE [invoice] ([DueDays] "
                        + "INT32 NOT NULL, [Kind] [Billing].[Kind])",
                "CREATE COLLECTION [Odd Names].[Line items] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [unit price] DECIMAL, "
                        + "[2nd] STRING)",
                "COMMIT MIGRATION"));
        return setup;
    }

    /** Rows for the golden records to decode; the kit's setup writes the rest. */
    static final List<String> GOLDEN_ROWS = List.of(
            "INSERT INTO [Billing].[Invoices] ([Id]: '0193f2a1-7b5c-7d13-8e2a-91b7c4d05f13', [Status]: 2, [Statuses]: "
                    + "[1, 3], [Big]: 9007199254740993, [Total]: ([Amount]: 12.50, [Currency]: 'SEK'), [Lines]: "
                    + "[([Amount]: 2, [Currency]: 'SEK', [Sku]: 'A-1', [Kind]: '550e8400-e29b-41d4-a716-446655440000')], "
                    + "[Grid]: [[([X]: 1)], []], [Part]: SUBTYPE [wind] ([Power]: 5, [Blades]: 3), [Parts]: [SUBTYPE "
                    + "[battery] ([Power]: 1, [Capacity]: 100)], [Pins]: [PIN(7, 1)], [Customer]: 7, [Embedding]: "
                    + "VECTOR[1, 2, 3, 4], [Day]: '2024-02-29', [At]: '12:34:56.7890123')",
            "INSERT INTO [Billing].[Invoices] ([Id]: '0193f2a1-7b5c-7d14-8e2a-91b7c4d05f13', [Status]: 1, [Total]: "
                    + "([Amount]: 0, [Currency]: 'EUR'))",
            "INSERT INTO [Billing].[Payments] SUBTYPE [card] ([Id]: 1, [Amount]: ([Amount]: 5, [Currency]: 'SEK'), "
                    + "[Last4]: '4242')");

    @BeforeAll
    void buildTheGoldenCatalog() {
        Servers.createDatabase(database);
        try (Connection connection = Servers.database(database)) {
            for (String statement : goldenSetup()) {
                connection.execute(statement);
            }
            for (String statement : GOLDEN_ROWS) {
                connection.execute(statement);
            }
        }
    }

    @AfterAll
    void dropTheDatabase() {
        Servers.dropDatabase(database);
    }

    private String url() {
        return Servers.withDatabase(Servers.plain(), database);
    }

    @Test
    void theServersCatalogIsTheRecordedOneAndGeneratesTheGoldenFile() throws IOException {
        Path golden = Path.of(System.getProperty("mnemic.codegen.golden"));
        try (Connection connection = Mnemic.connect(url())) {
            Catalog live = Catalog.read(connection);
            Path recording = Path.of(System.getProperty("mnemic.codegen.catalog"));
            Catalog normalized =
                    new Catalog("1.0.0", "golden", live.schemaLevel(), live.collections(), live.enums(), live.types());
            if ("1".equals(System.getenv("MNEMIC_UPDATE_GOLDEN"))) {
                Files.writeString(recording, normalized.toJson());
            }
            assertEquals(
                    "",
                    lineDifferences(Files.readString(recording), normalized.toJson()),
                    "the live catalog is the recorded one");
            String generated = Generator.generate(live, Generator.Options.of("io.mnemic.codegen.golden", "Golden"));
            String expected = Files.readString(golden);
            assertEquals(expected.substring(expected.indexOf('\n')), generated.substring(generated.indexOf('\n')));
            assertEquals(
                    "// Generated by mnemic-codegen from Mnemic " + connection.serverVersion() + ": database '"
                            + database + "', schema level " + connection.schemaLevel() + ".",
                    generated.substring(0, generated.indexOf('\n')));
        }
    }

    /** The lines that differ between two texts, with their numbers, empty when the texts are the same. */
    private static String lineDifferences(String expected, String actual) {
        String[] want = expected.split("\n", -1);
        String[] got = actual.split("\n", -1);
        StringBuilder differences = new StringBuilder();
        int shown = 0;
        for (int index = 0; index < Math.max(want.length, got.length) && shown < 40; index++) {
            String left = index < want.length ? want[index] : "<none>";
            String right = index < got.length ? got[index] : "<none>";
            if (!left.equals(right)) {
                differences
                        .append(index + 1)
                        .append(": recorded ")
                        .append(left)
                        .append(" | live ")
                        .append(right);
                differences.append('\n');
                shown++;
            }
        }
        return differences.toString();
    }

    @Test
    void theGoldenRecordsDecodeTheServersRowsAndRefuseAnotherShape() {
        try (Connection connection = Mnemic.connect(url())) {
            for (CollectionDescriptor<?> collection : Golden.COLLECTIONS) {
                collection.query(connection, "");
            }
            List<Golden.BillingInvoices> invoices =
                    Golden.BillingInvoices.COLLECTION.query(connection, "ORDER BY [Id]");
            Golden.BillingInvoices first = invoices.get(0);
            assertEquals(UUID.fromString("0193f2a1-7b5c-7d13-8e2a-91b7c4d05f13"), first.id());
            assertEquals(Golden.BillingStatus.PAID, first.status());
            assertEquals(List.of(Golden.BillingStatus.PENDING, Golden.BillingStatus.ITS_REFUNDED), first.statuses());
            assertEquals(Golden.Big.HUGE, first.big());
            assertEquals(new Golden.BillingMoney(new BigDecimal("12.50"), "SEK"), first.total());
            assertEquals(Golden.BillingKind.CARD, first.lines().get(0).kind());
            assertEquals(List.of(List.of(new Golden.BillingInvoicesGrid(1)), List.of()), first.grid());
            Golden.BillingInvoicesPartWind wind = assertInstanceOf(Golden.BillingInvoicesPartWind.class, first.part());
            assertEquals(3, wind.blades());
            assertEquals(5, wind.power());
            assertEquals(
                    100, ((Golden.BillingInvoicesPartsBattery) first.parts().get(0)).capacity());
            assertEquals(7L, first.pins().get(0).key());
            assertArrayEquals(new float[] {1, 2, 3, 4}, first.embedding());
            assertEquals(LocalDate.of(2024, 2, 29), first.day());
            assertEquals("none", first.note());
            assertTrue(first.meta().revision() >= 1);
            Golden.BillingInvoices second = invoices.get(1);
            assertNull(second.part());
            assertNull(second.lines());
            Golden.BillingPayments payment =
                    Golden.BillingPayments.COLLECTION.query(connection, "").get(0);
            Golden.BillingPaymentsCard card = assertInstanceOf(Golden.BillingPaymentsCard.class, payment);
            assertEquals("4242", card.last4());
            assertEquals(new Golden.BillingMoney(new BigDecimal("5"), "SEK"), payment.amount());
            List<Golden.KitOrders> orders = Golden.KitOrders.COLLECTION.query(connection, "ORDER BY [Id]");
            assertEquals(List.of(List.of(1L), List.of()), orders.get(0).groups());
            assertEquals(List.of(List.of(1L)), orders.get(1).groups());
            assertEquals(List.of(), orders.get(1).pins());
            assertNull(orders.get(1).pin());
            ShapeException shape = assertThrows(
                    ShapeException.class,
                    () -> connection.execute("FROM [Kit].[Scalars] SELECT [Id]").rows(Golden.KitScalars.DECODER));
            assertEquals(
                    "A row for KitScalars lacks the column I8.", shape.getMessage(), "the first field no column fills");
        }
    }

    @Test
    void namesHoldingBracketsAndApostrophesComeFromTheCatalogAsMqlWritesThemAndQueryTheirCollection() {
        String odd = Servers.unique("java_codegen_names");
        Servers.createDatabase(odd);
        try (Connection connection = Servers.database(odd)) {
            connection.execute("BEGIN MIGRATION 0");
            connection.execute("CREATE ENUM [Sales [EU]]].[It's] (INT32) VALUES (1 = 'One')");
            connection.execute("CREATE COLLECTION [Sales [EU]]].[a]]b] WITH SCHEMA ([Id] INT32 PRIMARY KEY, "
                    + "[O'Brien] STRING NOT NULL, [Kind] [Sales [EU]]].[It's])");
            connection.execute("COMMIT MIGRATION");
            connection.execute("INSERT INTO [Sales [EU]]].[a]]b] ([Id]: 1, [O'Brien]: 'x', [Kind]: 1)");
            Catalog catalog = Catalog.read(connection);
            Catalog.Collection collection = catalog.collections().stream()
                    .filter(each -> !MqlNames.same(MqlNames.parse(each.name()).get(0), "Mnemic"))
                    .findFirst()
                    .orElseThrow();
            assertEquals("[Sales [EU]]].[a]]b]", collection.name());
            assertEquals(List.of("Sales [EU]", "a]b"), MqlNames.parse(collection.name()));
            assertEquals("[Sales [EU]]].[It's]", catalog.enums().get(0).name());
            String generated = Generator.generate(catalog, Generator.Options.of("shop", "Odd"));
            assertTrue(generated.contains("public record SalesEUAB("), generated);
            assertTrue(generated.contains("public enum SalesEUIts"), generated);
            assertTrue(generated.contains("public static final String O_BRIEN = \"[O'Brien]\";"), generated);
            CollectionDescriptor<String> descriptor = new CollectionDescriptor<>(
                    collection.name(), "Id", false, null, row -> row.get("O'Brien", String.class));
            assertEquals(List.of("x"), descriptor.query(connection, "WHERE [Id] = @id", Map.of("id", 1)));
        } finally {
            Servers.dropDatabase(odd);
        }
    }

    @Test
    void theCommandWritesTheFileAndChecksIt(@TempDir Path folder) throws IOException {
        Path out = folder.resolve("src/main/java/com/example/shop/Shop.java");
        ByteArrayOutputStream printed = new ByteArrayOutputStream();
        ByteArrayOutputStream errors = new ByteArrayOutputStream();
        PrintStream stdout = new PrintStream(printed, true, StandardCharsets.UTF_8);
        PrintStream stderr = new PrintStream(errors, true, StandardCharsets.UTF_8);
        List<String> args = List.of("--url", url(), "--out", out.toString(), "--collection", "[Kit].[Orders]");
        assertEquals(0, Main.run(args, name -> null, stdout, stderr), errors.toString(StandardCharsets.UTF_8));
        String written = Files.readString(out);
        assertTrue(written.contains("package com.example.shop;"));
        assertTrue(written.contains("public final class Shop {"));
        assertTrue(printed.toString(StandardCharsets.UTF_8).contains("Wrote " + out + "."));
        List<String> check = new ArrayList<>(args);
        check.add("--check");
        assertEquals(0, Main.run(check, name -> null, stdout, stderr));
        Files.writeString(out, written + "// edited\n");
        assertEquals(1, Main.run(check, name -> null, stdout, stderr));
        assertTrue(errors.toString(StandardCharsets.UTF_8).contains("is stale"));
        assertEquals(
                1,
                Main.run(
                        List.of("--out", out.toString(), "--collection", "[Kit].[Nothing]"),
                        Map.of("MNEMIC_URL", url())::get,
                        stdout,
                        stderr));
        assertTrue(errors.toString(StandardCharsets.UTF_8).contains("The catalog has no collection [Kit].[Nothing]."));
        // A {database} in --out names the URL's own database, whose folder then names the package.
        String perDatabase =
                folder.resolve("src/main/java/app/{database}/Shop.java").toString();
        assertEquals(
                0,
                Main.run(
                        List.of("--url", url(), "--out", perDatabase, "--collection", "[Kit].[Orders]"),
                        name -> null,
                        stdout,
                        stderr),
                errors.toString(StandardCharsets.UTF_8));
        assertTrue(Files.readString(folder.resolve("src/main/java/app/" + database + "/Shop.java"))
                .contains("package app." + database + ";"));
    }

    /**
     * For a command given no {@code --fingerprint}, {@code MNEMIC_TLS_FINGERPRINT} trusts the TLS server by its
     * certificate fingerprint, which a command without one fails to trust, exit code 1; set but empty it is a mistaken
     * option, exit code 2 before anything connects and nothing written, never a command without a fingerprint. The
     * URL's own {@code ?fingerprint=} trusts the server too, also for a {@code --database} the command puts in the
     * URL's path in place of its own.
     */
    @Test
    void theServersFingerprintTrustsItFromTheVariableOrTheUrlAndSetButEmptyIsMistaken(@TempDir Path folder)
            throws IOException {
        String secure = Servers.unique("java_codegen_tls");
        try (Connection connection = Mnemic.connect(Servers.tls(), Servers.byFingerprint())) {
            connection.execute(
                    Statement.builder().text("CREATE DATABASE ").name(secure).build());
        }
        try {
            Path out = folder.resolve("src/main/java/app/Secure.java");
            List<String> args = List.of("--url", Servers.withDatabase(Servers.tls(), secure), "--out", out.toString());
            ByteArrayOutputStream errors = new ByteArrayOutputStream();
            PrintStream stdout = new PrintStream(new ByteArrayOutputStream(), true, StandardCharsets.UTF_8);
            PrintStream stderr = new PrintStream(errors, true, StandardCharsets.UTF_8);
            assertEquals(2, Main.run(args, Map.of("MNEMIC_TLS_FINGERPRINT", "")::get, stdout, stderr));
            assertTrue(
                    errors.toString(StandardCharsets.UTF_8).contains("MNEMIC_TLS_FINGERPRINT is set but empty"),
                    errors.toString(StandardCharsets.UTF_8));
            assertTrue(Files.notExists(out), "nothing is written");
            assertEquals(1, Main.run(args, name -> null, stdout, stderr), errors.toString(StandardCharsets.UTF_8));
            assertTrue(Files.notExists(out), "nothing is written");
            assertEquals(
                    0,
                    Main.run(args, Map.of("MNEMIC_TLS_FINGERPRINT", Servers.fingerprint())::get, stdout, stderr),
                    errors.toString(StandardCharsets.UTF_8));
            assertTrue(Files.readString(out).contains("database '" + secure + "'"), Files.readString(out));
            String withFingerprint = "?fingerprint=" + Servers.fingerprint();
            for (List<String> trusting : List.of(
                    List.of(
                            "--url",
                            Servers.withDatabase(Servers.tls(), secure) + withFingerprint,
                            "--out",
                            out.toString()),
                    List.of("--url", Servers.tls() + withFingerprint, "--database", secure, "--out", out.toString()),
                    List.of(
                            "--url",
                            Servers.withDatabase(Servers.tls(), secure) + withFingerprint,
                            "--fingerprint",
                            Servers.fingerprint().toLowerCase(java.util.Locale.ROOT),
                            "--out",
                            out.toString()))) {
                Files.deleteIfExists(out);
                assertEquals(0, Main.run(trusting, name -> null, stdout, stderr), trusting + ": " + errors);
                assertTrue(Files.readString(out).contains("database '" + secure + "'"), Files.readString(out));
            }
        } finally {
            try (Connection connection = Mnemic.connect(Servers.tls(), Servers.byFingerprint())) {
                connection.execute(
                        Statement.builder().text("DROP DATABASE ").name(secure).build());
            }
        }
    }
}
