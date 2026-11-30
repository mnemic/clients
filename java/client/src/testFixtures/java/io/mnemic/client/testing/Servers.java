// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.testing;

import static org.junit.jupiter.api.Assertions.fail;

import io.mnemic.client.Connection;
import io.mnemic.client.ConnectionOptions;
import io.mnemic.client.Mnemic;
import io.mnemic.client.ServerException;
import io.mnemic.client.Statement;
import io.mnemic.client.TlsOptions;
import io.mnemic.client.internal.transport.ConnectionUrl;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.security.SecureRandom;
import java.util.HexFormat;

/**
 * The live servers the integration tests of every module run against, named by {@code MNEMIC_TEST_URL},
 * {@code MNEMIC_TEST_TLS_URL} and {@code MNEMIC_TEST_TLS_FINGERPRINT}. A missing variable fails the test that needs it,
 * never skips it.
 */
public final class Servers {
    /** A suffix unique to this run, so concurrent runs against one server never share a database or a user. */
    public static final String RUN = HexFormat.of().formatHex(SecureRandom.getSeed(4));

    private Servers() {}

    private static String variable(String name) {
        String value = System.getenv(name);
        if (value == null || value.isBlank()) {
            fail("The integration tests need " + name + " ("
                    + "see AGENTS.md, testing against a server); it is not set.");
        }
        return value;
    }

    /** The plaintext server's URL, without a database. */
    public static String plain() {
        return variable("MNEMIC_TEST_URL");
    }

    /** The TLS server's URL, without a database. */
    public static String tls() {
        return variable("MNEMIC_TEST_TLS_URL");
    }

    /** The TLS server's certificate fingerprint, as its startup log prints it. */
    public static String fingerprint() {
        return variable("MNEMIC_TEST_TLS_FINGERPRINT");
    }

    /** The password of the plaintext server's user. */
    public static String password() {
        return ConnectionUrl.parse(plain()).password();
    }

    /** A URL with a database segment. */
    public static String withDatabase(String base, String database) {
        String root = base.endsWith("/") ? base : base + "/";
        return root + URLEncoder.encode(database, StandardCharsets.UTF_8).replace("+", "%20");
    }

    /** A URL with other credentials. */
    public static String withUser(String base, String user, String password) {
        ConnectionUrl url = ConnectionUrl.parse(base);
        String encodedUser = URLEncoder.encode(user, StandardCharsets.UTF_8);
        String encodedPassword = URLEncoder.encode(password, StandardCharsets.UTF_8);
        return (url.tls() ? "tcps://" : "tcp://") + encodedUser + ":" + encodedPassword + "@" + url.authority() + "/"
                + URLEncoder.encode(url.database(), StandardCharsets.UTF_8);
    }

    /** Options that trust the TLS server by its certificate fingerprint. */
    public static ConnectionOptions byFingerprint() {
        return ConnectionOptions.builder()
                .tls(TlsOptions.builder().fingerprint(fingerprint()).build())
                .build();
    }

    /** A name unique to this run. */
    public static String unique(String prefix) {
        return prefix + "_" + RUN + "_" + HexFormat.of().formatHex(SecureRandom.getSeed(3));
    }

    /** A server-level connection to the plaintext server as its administrator. */
    public static Connection admin() {
        return Mnemic.connect(plain());
    }

    /** Creates a database on the plaintext server. */
    public static void createDatabase(String name) {
        try (Connection connection = admin()) {
            connection.execute(
                    Statement.builder().text("CREATE DATABASE ").name(name).build());
        }
    }

    /** Drops a database on the plaintext server, if it exists. */
    public static void dropDatabase(String name) {
        try (Connection connection = admin()) {
            connection.execute(
                    Statement.builder().text("DROP DATABASE ").name(name).build());
        } catch (ServerException missing) {
            // The database is already gone, as a scenario that drops it leaves it.
        }
    }

    /** A connection to a database of the plaintext server. */
    public static Connection database(String name) {
        return Mnemic.connect(withDatabase(plain(), name));
    }
}
