// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.testing.Servers;
import org.junit.jupiter.api.Test;

/**
 * A large result streams with bounded memory: 20,000 rows of 2 KiB each, about 40 MiB, read through a buffer of 50 rows
 * in a JVM of 256 MiB, the connection never holding more than its buffer and one read's rows unread.
 */
class StreamingOnlineTest {
    private static final int ROWS = 20_000;
    private static final int BATCH = 1_000;
    private static final int BUFFER = 50;

    @Test
    void aLargeResultStreamsThroughABoundedBuffer() {
        String database = Servers.unique("java_stream");
        Servers.createDatabase(database);
        String text = "x".repeat(2048);
        try (Connection writer = Servers.database(database)) {
            writer.execute("BEGIN MIGRATION 0");
            writer.execute("CREATE COLLECTION [Java].[Large] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Text] STRING)");
            writer.execute("COMMIT MIGRATION");
            for (int first = 0; first < ROWS; first += BATCH) {
                Statement.Builder insert = Statement.builder().text("INSERT INTO [Java].[Large] (");
                for (int id = first; id < first + BATCH; id++) {
                    insert.text(id == first ? "(" : ", (")
                            .text("[Id]: ")
                            .value(id)
                            .text(", [Text]: ")
                            .value(text)
                            .text(")");
                }
                Outcome inserted = writer.execute(insert.text(")").build());
                assertEquals(BATCH, inserted.affectedCount());
            }
        }
        ConnectionOptions options =
                ConnectionOptions.builder().rowBuffer(BUFFER, 64 * 1024).build();
        String url = Servers.withDatabase(Servers.plain(), database);
        try (Connection connection = Mnemic.connect(url, options);
                Rows rows = connection.query("FROM [Java].[Large] ORDER BY [Id] SELECT [Id], [Text]")) {
            long count = 0;
            for (Row row : rows) {
                assertEquals((int) count, row.get("Id", Integer.class));
                assertEquals(2048, row.get("Text", String.class).length());
                count++;
                if (count % 2_000 == 0) {
                    Thread.sleep(20);
                }
            }
            assertEquals(ROWS, count);
            int held = ((WireConnection) connection).maxBufferedRows();
            // One read of the socket is at most 64 KiB, which holds at most 32 rows of 2 KiB.
            assertTrue(held <= BUFFER + 32, () -> "the connection held " + held + " unread rows");
        } catch (InterruptedException interruption) {
            Thread.currentThread().interrupt();
            throw new AssertionError(interruption);
        } finally {
            Servers.dropDatabase(database);
        }
    }
}
