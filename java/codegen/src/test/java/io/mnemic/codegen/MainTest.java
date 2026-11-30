// SPDX-License-Identifier: Apache-2.0
package io.mnemic.codegen;

import static org.junit.jupiter.api.Assertions.assertAll;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;
import static org.junit.jupiter.api.Assertions.fail;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.PrintStream;
import java.net.ServerSocket;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.KeyStore;
import java.security.cert.X509Certificate;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.TimeUnit;
import javax.net.ssl.TrustManagerFactory;
import javax.net.ssl.X509TrustManager;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/** The command's options and exit codes: 0 done, 1 stale or failed, 2 a mistaken option. */
class MainTest {
    private record Ran(int code, String out, String err) {}

    private static Ran run(List<String> args, Map<String, String> environment) {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        ByteArrayOutputStream err = new ByteArrayOutputStream();
        int code = Main.run(
                args,
                environment::get,
                new PrintStream(out, true, StandardCharsets.UTF_8),
                new PrintStream(err, true, StandardCharsets.UTF_8));
        return new Ran(code, out.toString(StandardCharsets.UTF_8), err.toString(StandardCharsets.UTF_8));
    }

    private static final String OUT = "src/main/java/com/example/shop/Shop.java";

    /** A URL whose port refuses every connection, which a command that connects fails on with exit code 1. */
    private static final String REFUSING = "tcp://sa:pw@127.0.0.1:1/shop";

    /**
     * An option that is missing, unknown or malformed exits with 2 and the usage before anything connects: a flag given
     * a value, which it takes none of, and a file {@code --out} names for a database, from the URL or a
     * {@code --database}, that is no Java class or lies in no package, which every database's file is checked for
     * before the first connection.
     */
    @Test
    void aMistakenOptionExitsWithTwoAndTheUsage() {
        String perDatabase = "src/main/java/app/{database}.java";
        for (List<String> args : List.of(
                List.of("--url", REFUSING, "--out", OUT, "--check=false"),
                List.of("--url", REFUSING, "--out", OUT, "--check="),
                List.of("--help=x"),
                List.of("--url", REFUSING, "--out", OUT, "--help=no"),
                List.of("--url", REFUSING, "--out", perDatabase, "--database", "my-shop"),
                List.of("--url", "tcp://sa:pw@127.0.0.1:1/my-shop", "--out", perDatabase),
                List.of("--url", REFUSING, "--out", "{database}/Shop.java", "--database", "shop"),
                List.of(
                        "--url",
                        REFUSING,
                        "--out",
                        "src/main/java/{database}/Shop.java",
                        "--database",
                        "good",
                        "--database",
                        "1st"),
                List.of("--url", REFUSING, "--out", OUT, "--package", "1shop"),
                List.of("--url", REFUSING, "--out", OUT, "--package", ""),
                List.of("--url", REFUSING, "--out", "Shop.java", "--package", "shop.class"))) {
            Ran ran = run(args, Map.of());
            assertEquals(2, ran.code(), args + ": " + ran.err());
            assertTrue(ran.err().contains("Usage: mnemic-codegen"), args + ": " + ran.err());
            assertEquals("", ran.out(), args.toString());
        }
        for (List<String> args : List.of(
                List.of("--schema", "x"),
                List.of("stray"),
                List.of("--out", OUT),
                List.of("--url", "tcp://sa:pw@127.0.0.1:1/shop"),
                List.of("--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", OUT, "--database", "a", "--database", "b"),
                List.of("--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", "Shop.java"),
                List.of("--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", "src/main/java/shop/shop.txt"),
                List.of("--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", "src/main/java/shop/Sh\0op.java"),
                List.of("--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", "{database}/Sh\0op.java"),
                List.of("--url"))) {
            Ran ran = run(args, Map.of());
            assertEquals(2, ran.code(), args + ": " + ran.err());
            assertTrue(ran.err().contains("Usage: mnemic-codegen"), ran.err());
            assertEquals("", ran.out(), args.toString());
        }
        Ran badUrl = run(List.of("--url", "tcp://h/db?x=1", "--out", OUT), Map.of());
        assertEquals(2, badUrl.code(), badUrl.err());
        assertTrue(badUrl.err().startsWith("mnemic-codegen: "), badUrl.err());
        Ran badFingerprint = run(List.of("--url", "tcps://sa:pw@h/db", "--out", OUT, "--fingerprint", "zz"), Map.of());
        assertEquals(2, badFingerprint.code(), badFingerprint.err());
    }

    private static final String FINGERPRINT = "B93E1B9B06A30D8B231C094ABC7F467BBFBFAFD98B23A1C1FE32AAAC8211F854";

    /** Another fingerprint, which names another key than {@link #FINGERPRINT}. */
    private static final String OTHER = "5C8FF8EBC0FDA8176E71306CCD79810780031F5D787BCEA74C5B4549AB9BC3B6";

    /** {@link #FINGERPRINT} in lower case with a colon between every two pairs, the same bytes spelled otherwise. */
    private static final String SPELLED_OTHERWISE =
            FINGERPRINT.toLowerCase(java.util.Locale.ROOT).replaceAll("(..)(?!$)", "$1:");

    /** A URL of a port nothing listens on, which a command that connects fails on with exit code 1. */
    private static String closed(String scheme, String database) throws IOException {
        try (ServerSocket free = new ServerSocket(0)) {
            return scheme + "://sa:pw@127.0.0.1:" + free.getLocalPort() + "/" + database;
        }
    }

    /**
     * An option the URL or the other options cannot take is mistaken, exit code 2, before anything connects, so a port
     * nothing listens on, which fails with 1, never answers it: a URL bound to no database without {@code --database},
     * a {@code --database} or {@code --namespace} of white space alone by framing.md's White_Space, a
     * {@code --collection} not written {@code [Namespace].[Name]}, a fingerprint that is malformed or that comes with
     * a {@code tcp://} URL, authorities for a {@code tcp://} URL, a fingerprint, the option's or the URL's, with
     * authorities, which it would replace, and an option's fingerprint that names another key than the URL's.
     */
    @Test
    void anOptionTheOthersCannotTakeExitsWithTwoBeforeAnythingConnects(@TempDir Path folder) throws Exception {
        String pem = authority(folder).toString();
        String plain = closed("tcp", "shop");
        String secure = closed("tcps", "shop");
        String trusting = secure + "?fingerprint=" + FINGERPRINT;
        Map<List<String>, Map<String, String>> mistaken = new LinkedHashMap<>();
        mistaken.put(List.of("--url", closed("tcp", ""), "--out", OUT), Map.of());
        mistaken.put(List.of("--url", closed("tcp", "%20%09"), "--out", OUT), Map.of());
        mistaken.put(List.of("--url", closed("tcp", "%C2%A0"), "--out", OUT), Map.of());
        mistaken.put(List.of("--out", OUT), Map.of("MNEMIC_URL", closed("tcp", "%E3%80%80")));
        mistaken.put(List.of("--url", plain, "--out", OUT, "--database", ""), Map.of());
        mistaken.put(List.of("--url", plain, "--out", OUT, "--database", " "), Map.of());
        mistaken.put(List.of("--url", plain, "--out", OUT, "--database", " "), Map.of());
        mistaken.put(List.of("--url", plain, "--out", OUT, "--database", "shop\uD800"), Map.of());
        mistaken.put(List.of("--url", plain, "--out", OUT, "--namespace", ""), Map.of());
        mistaken.put(List.of("--url", plain, "--out", OUT, "--namespace", "　"), Map.of());
        mistaken.put(List.of("--url", plain, "--out", OUT, "--collection", "Shop.Orders"), Map.of());
        mistaken.put(List.of("--url", plain, "--out", OUT, "--collection", ""), Map.of());
        mistaken.put(List.of("--url", plain, "--out", OUT, "--collection", "[ ]"), Map.of());
        mistaken.put(List.of("--url", plain, "--out", OUT, "--collection", "[]"), Map.of());
        mistaken.put(List.of("--url", plain, "--out", OUT, "--collection", "[A].[B].[C]"), Map.of());
        mistaken.put(List.of("--url", plain, "--out", OUT, "--collection", "[Shop].[Orders"), Map.of());
        mistaken.put(List.of("--url", plain, "--out", OUT, "--collection", "[Orders]"), Map.of());
        mistaken.put(List.of("--url", plain, "--out", OUT, "--collection", "[a]]b]"), Map.of());
        mistaken.put(List.of("--url", plain, "--out", OUT, "--fingerprint", FINGERPRINT), Map.of());
        mistaken.put(List.of("--url", plain, "--out", OUT, "--fingerprint", ""), Map.of());
        mistaken.put(List.of("--url", plain, "--out", OUT, "--fingerprint", "  "), Map.of());
        mistaken.put(List.of("--url", secure, "--out", OUT, "--fingerprint", ""), Map.of());
        mistaken.put(List.of("--url", plain, "--out", OUT, "--ca-file", pem), Map.of());
        mistaken.put(List.of("--url", secure, "--out", OUT, "--fingerprint", FINGERPRINT, "--ca-file", pem), Map.of());
        mistaken.put(List.of("--url", trusting, "--out", OUT, "--ca-file", pem), Map.of());
        mistaken.put(List.of("--url", trusting, "--out", OUT, "--fingerprint", OTHER), Map.of());
        mistaken.put(List.of("--url", trusting, "--out", OUT), Map.of("MNEMIC_TLS_FINGERPRINT", OTHER));
        for (Map.Entry<List<String>, Map<String, String>> each : mistaken.entrySet()) {
            Ran ran = run(each.getKey(), each.getValue());
            String called = each.getKey() + " " + each.getValue();
            assertEquals(2, ran.code(), called + ": " + ran.err());
            assertTrue(ran.err().startsWith("mnemic-codegen: "), called + ": " + ran.err());
            assertEquals("", ran.out(), called);
        }
        Map<List<String>, Map<String, String>> connecting = new LinkedHashMap<>();
        connecting.put(
                List.of(
                        "--url",
                        closed("tcp", ""),
                        "--out",
                        "src/main/java/{database}/Shop.java",
                        "--database",
                        "shop"),
                Map.of());
        connecting.put(
                List.of("--url", closed("tcp", "shop"), "--out", "src/main/java/{database}/Shop.java"), Map.of());
        connecting.put(List.of("--url", plain, "--out", "Shop.java", "--package", "com.example.shop"), Map.of());
        connecting.put(
                List.of("--url", plain, "--out", OUT, "--namespace", "Shop", "--collection", "[Shop].[a]]b]"),
                Map.of());
        connecting.put(List.of("--url", secure, "--out", OUT, "--fingerprint", FINGERPRINT), Map.of());
        connecting.put(List.of("--url", secure, "--out", OUT, "--ca-file", pem), Map.of());
        connecting.put(List.of("--url", trusting, "--out", OUT), Map.of());
        connecting.put(List.of("--url", trusting, "--out", OUT, "--fingerprint", SPELLED_OTHERWISE), Map.of());
        connecting.put(List.of("--url", trusting, "--out", OUT), Map.of("MNEMIC_TLS_FINGERPRINT", SPELLED_OTHERWISE));
        connecting.put(
                List.of(
                        "--url",
                        closed("tcps", "") + "?fingerprint=" + FINGERPRINT,
                        "--out",
                        "src/main/java/{database}/Shop.java",
                        "--database",
                        "shop"),
                Map.of());
        for (Map.Entry<List<String>, Map<String, String>> each : connecting.entrySet()) {
            Ran ran = run(each.getKey(), each.getValue());
            assertEquals(1, ran.code(), each.getKey() + " " + each.getValue() + ": " + ran.err());
            assertTrue(ran.err().startsWith("mnemic-codegen: Could not connect"), ran.err());
        }
    }

    /**
     * A run of the command: its options, its environment, its exit code and what the first line of its error output
     * says, which it ends with when what it says ends with a full stop, as a whole refusal does.
     */
    private record Case(List<String> args, Map<String, String> environment, int code, String says) {}

    /**
     * An option given is used as given, empty included, and never falls back to its environment variable or to no
     * value, so an empty {@code --url}, {@code --fingerprint}, {@code --out} or {@code --ca-file} exits with 2 naming
     * the option, and so does a {@code --ca-file} the platform's file system cannot name; {@code MNEMIC_URL} and
     * {@code MNEMIC_TLS_FINGERPRINT} are read only for an option left out, and used as set too: set but empty, set to
     * white space alone or malformed, each exits with 2 before anything connects, naming the variable, and only an unset
     * one leaves the option without a value. An empty option's refusal says only that it is empty, since leaving it out
     * or giving it a value may each be refused in turn, and an empty variable's offers only a remedy the command takes:
     * {@code --fingerprint} only where a fingerprint can be used, on a {@code tcps://} URL without {@code --ca-file}. A
     * port nothing listens on, which a command that connects fails on with 1, tells a value used from one that was
     * not.
     */
    @Test
    void aValueIsUsedAsGivenAndOnlyAnUnsetVariableGivesNoValue(@TempDir Path folder) throws Exception {
        String pem = authority(folder).toString();
        String plain = closed("tcp", "shop");
        String secure = closed("tcps", "shop");
        String refused = "Could not connect";
        String emptyUrl =
                "mnemic-codegen: MNEMIC_URL is set but empty, which is no URL: set it to a URL, or give --url.";
        String emptyUrlOption = "mnemic-codegen: --url is empty, which is no URL.";
        String emptyVariable =
                "mnemic-codegen: MNEMIC_TLS_FINGERPRINT is set but empty, which is no fingerprint: unset it.";
        String emptyVariableOrOption =
                "mnemic-codegen: MNEMIC_TLS_FINGERPRINT is set but empty, which is no fingerprint:"
                        + " unset it, or give --fingerprint.";
        String emptyOption = "mnemic-codegen: --fingerprint is empty, which is no fingerprint.";
        String malformedVariable = "MNEMIC_TLS_FINGERPRINT: A certificate fingerprint";
        String emptyOut = "--out is empty, which names no file.";
        String emptyCaFile = "mnemic-codegen: --ca-file is empty, which names no file.";
        String unnamedCaFile = "mnemic-codegen: --ca-file names no file this system can hold: ";
        List<Case> cases = new java.util.ArrayList<>(List.of(
                new Case(List.of("--out", OUT), Map.of(), 2, "Both --url (or MNEMIC_URL) and --out are required."),
                new Case(List.of("--out", OUT), Map.of("MNEMIC_URL", ""), 2, emptyUrl),
                new Case(List.of("--out", OUT), Map.of("MNEMIC_URL", " "), 2, "MNEMIC_URL: "),
                new Case(List.of("--out", OUT), Map.of("MNEMIC_URL", "\t"), 2, "MNEMIC_URL: "),
                new Case(List.of("--out", OUT), Map.of("MNEMIC_URL", "\u3000"), 2, "MNEMIC_URL: "),
                new Case(List.of("--out", OUT), Map.of("MNEMIC_URL", " " + plain), 2, "MNEMIC_URL: "),
                new Case(List.of("--out", OUT), Map.of("MNEMIC_URL", "tcp://h/db?x=1"), 2, "MNEMIC_URL: "),
                new Case(List.of("--out", OUT), Map.of("MNEMIC_URL", "http://h/db"), 2, "MNEMIC_URL: "),
                new Case(List.of("--out", OUT), Map.of("MNEMIC_URL", plain), 1, refused),
                new Case(List.of("--url", plain, "--out", OUT), Map.of("MNEMIC_URL", ""), 1, refused),
                new Case(List.of("--url", plain, "--out", OUT), Map.of("MNEMIC_URL", "tcp://h/db?x=1"), 1, refused),
                new Case(List.of("--url", "", "--out", OUT), Map.of("MNEMIC_URL", plain), 2, emptyUrlOption),
                new Case(List.of("--url", "", "--out", OUT), Map.of(), 2, emptyUrlOption),
                new Case(List.of("--url=", "--out", OUT), Map.of("MNEMIC_URL", plain), 2, emptyUrlOption),
                new Case(List.of("--url", " ", "--out", OUT), Map.of("MNEMIC_URL", plain), 2, "--url: "),
                new Case(List.of("--url", secure, "--out", OUT), Map.of(), 1, refused),
                new Case(List.of("--url", plain, "--out", OUT), Map.of(), 1, refused),
                new Case(
                        List.of("--url", secure, "--out", OUT),
                        Map.of("MNEMIC_TLS_FINGERPRINT", ""),
                        2,
                        emptyVariableOrOption),
                new Case(List.of("--url", plain, "--out", OUT), Map.of("MNEMIC_TLS_FINGERPRINT", ""), 2, emptyVariable),
                new Case(
                        List.of("--out", OUT),
                        Map.of("MNEMIC_URL", secure, "MNEMIC_TLS_FINGERPRINT", ""),
                        2,
                        emptyVariableOrOption),
                new Case(
                        List.of("--url", secure, "--out", OUT, "--ca-file", pem),
                        Map.of("MNEMIC_TLS_FINGERPRINT", ""),
                        2,
                        emptyVariable),
                new Case(
                        List.of("--url", secure, "--out", OUT),
                        Map.of("MNEMIC_TLS_FINGERPRINT", "  "),
                        2,
                        malformedVariable),
                new Case(
                        List.of("--url", plain, "--out", OUT),
                        Map.of("MNEMIC_TLS_FINGERPRINT", "  "),
                        2,
                        malformedVariable),
                new Case(
                        List.of("--url", plain, "--out", OUT),
                        Map.of("MNEMIC_TLS_FINGERPRINT", "\u00A0\u2007"),
                        2,
                        malformedVariable),
                new Case(
                        List.of("--url", secure, "--out", OUT),
                        Map.of("MNEMIC_TLS_FINGERPRINT", "\t"),
                        2,
                        malformedVariable),
                new Case(
                        List.of("--url", secure, "--out", OUT),
                        Map.of("MNEMIC_TLS_FINGERPRINT", "zz"),
                        2,
                        malformedVariable),
                new Case(
                        List.of("--url", secure, "--out", OUT),
                        Map.of("MNEMIC_TLS_FINGERPRINT", FINGERPRINT + "00"),
                        2,
                        malformedVariable),
                new Case(
                        List.of("--url", secure, "--out", OUT),
                        Map.of("MNEMIC_TLS_FINGERPRINT", FINGERPRINT.replaceAll("(..)(?!$)", "$1 ")),
                        2,
                        malformedVariable),
                new Case(
                        List.of("--url", secure, "--out", OUT),
                        Map.of("MNEMIC_TLS_FINGERPRINT", FINGERPRINT),
                        1,
                        refused),
                new Case(
                        List.of("--url", plain, "--out", OUT),
                        Map.of("MNEMIC_TLS_FINGERPRINT", FINGERPRINT),
                        2,
                        "MNEMIC_TLS_FINGERPRINT names a certificate fingerprint"),
                new Case(
                        List.of("--url", secure, "--out", OUT, "--ca-file", pem),
                        Map.of("MNEMIC_TLS_FINGERPRINT", FINGERPRINT),
                        2,
                        "MNEMIC_TLS_FINGERPRINT trusts one key"),
                new Case(
                        List.of("--url", secure + "?fingerprint=" + FINGERPRINT, "--out", OUT, "--ca-file", pem),
                        Map.of(),
                        2,
                        "--url's fingerprint trusts one key"),
                new Case(
                        List.of("--out", OUT, "--ca-file", pem),
                        Map.of("MNEMIC_URL", secure + "?fingerprint=" + FINGERPRINT),
                        2,
                        "MNEMIC_URL's fingerprint trusts one key"),
                new Case(
                        List.of("--url", secure + "?fingerprint=" + FINGERPRINT, "--out", OUT),
                        Map.of("MNEMIC_TLS_FINGERPRINT", OTHER),
                        2,
                        "MNEMIC_TLS_FINGERPRINT names another key than the fingerprint of --url"),
                new Case(
                        List.of("--url", secure + "?fingerprint=" + FINGERPRINT, "--out", OUT, "--fingerprint", OTHER),
                        Map.of(),
                        2,
                        "--fingerprint names another key than the fingerprint of --url"),
                new Case(
                        List.of("--url", secure + "?fingerprint=" + FINGERPRINT, "--out", OUT),
                        Map.of("MNEMIC_TLS_FINGERPRINT", ""),
                        2,
                        emptyVariableOrOption),
                new Case(
                        List.of("--url", secure, "--out", OUT, "--fingerprint", FINGERPRINT),
                        Map.of("MNEMIC_TLS_FINGERPRINT", ""),
                        1,
                        refused),
                new Case(
                        List.of("--url", secure, "--out", OUT, "--fingerprint", FINGERPRINT),
                        Map.of("MNEMIC_TLS_FINGERPRINT", "zz"),
                        1,
                        refused),
                new Case(
                        List.of("--url", secure, "--out", OUT, "--fingerprint", ""),
                        Map.of("MNEMIC_TLS_FINGERPRINT", FINGERPRINT),
                        2,
                        emptyOption),
                new Case(List.of("--url", secure, "--out", OUT, "--fingerprint="), Map.of(), 2, emptyOption),
                new Case(List.of("--url", plain, "--out", OUT, "--fingerprint", ""), Map.of(), 2, emptyOption),
                new Case(
                        List.of("--url", secure, "--out", OUT, "--fingerprint", " "),
                        Map.of("MNEMIC_TLS_FINGERPRINT", FINGERPRINT),
                        2,
                        "--fingerprint: A certificate fingerprint"),
                new Case(List.of("--url", plain, "--out", ""), Map.of(), 2, emptyOut),
                new Case(List.of("--url", plain, "--out="), Map.of(), 2, emptyOut),
                new Case(List.of("--out", ""), Map.of("MNEMIC_URL", plain), 2, emptyOut),
                new Case(List.of("--url", secure, "--out", OUT, "--ca-file", ""), Map.of(), 2, emptyCaFile),
                new Case(List.of("--url", secure, "--out", OUT, "--ca-file="), Map.of(), 2, emptyCaFile),
                new Case(List.of("--url", secure, "--out", OUT, "--ca-file", "ca\0.pem"), Map.of(), 2, unnamedCaFile)));
        if (System.getProperty("os.name").startsWith("Windows")) {
            // Windows names no file holding a < or ending in a space, which another system's path may.
            cases.add(new Case(
                    List.of("--url", secure, "--out", OUT, "--ca-file", "a<b.pem"), Map.of(), 2, unnamedCaFile));
            cases.add(new Case(List.of("--url", secure, "--out", OUT, "--ca-file", " "), Map.of(), 2, unnamedCaFile));
        }
        assertAll(cases.stream().map(each -> () -> {
            Ran ran = run(each.args(), each.environment());
            String called = each.args() + " " + each.environment();
            assertEquals(each.code(), ran.code(), called + ": " + ran.err());
            String first = ran.err().lines().findFirst().orElse("");
            assertTrue(
                    each.says().endsWith(".") ? first.endsWith(each.says()) : first.contains(each.says()),
                    called + ": " + ran.err());
            assertEquals("", ran.out(), called);
        }));
    }

    /**
     * The command reads the process's own environment through a lookup that tells a variable set but empty from one
     * that is not set, as a platform's environment does: run as a process of its own, an empty {@code MNEMIC_URL} or
     * {@code MNEMIC_TLS_FINGERPRINT} exits with 2 before anything connects, and with the fingerprint unset it connects,
     * and fails with 1.
     */
    @Test
    void theProcessEnvironmentTellsAnEmptyVariableFromAnUnsetOne(@TempDir Path folder) throws Exception {
        String secure = closed("tcps", "shop");
        Map<Map<String, String>, Integer> codes = new LinkedHashMap<>();
        codes.put(Map.of("MNEMIC_URL", ""), 2);
        codes.put(Map.of("MNEMIC_URL", secure, "MNEMIC_TLS_FINGERPRINT", ""), 2);
        codes.put(Map.of("MNEMIC_URL", secure), 1);
        Path log = folder.resolve("output.txt");
        for (Map.Entry<Map<String, String>, Integer> each : codes.entrySet()) {
            ProcessBuilder builder = new ProcessBuilder(
                            Path.of(System.getProperty("java.home"), "bin", "java")
                                    .toString(),
                            "-cp",
                            System.getProperty("java.class.path"),
                            Main.class.getName(),
                            "--out",
                            OUT)
                    .directory(folder.toFile())
                    .redirectErrorStream(true)
                    .redirectOutput(log.toFile());
            builder.environment().remove("MNEMIC_URL");
            builder.environment().remove("MNEMIC_TLS_FINGERPRINT");
            builder.environment().putAll(each.getKey());
            Process process = builder.start();
            if (!process.waitFor(60, TimeUnit.SECONDS)) {
                process.destroyForcibly();
                fail("mnemic-codegen ran longer than 60 seconds with " + each.getKey() + ":" + System.lineSeparator()
                        + Files.readString(log));
            }
            String output = Files.readString(log, StandardCharsets.UTF_8);
            assertEquals((int) each.getValue(), process.exitValue(), each.getKey() + ": " + output);
            for (Map.Entry<String, String> variable : each.getKey().entrySet()) {
                if (variable.getValue().isEmpty()) {
                    assertTrue(output.contains(variable.getKey() + " is set but empty"), each.getKey() + ": " + output);
                }
            }
        }
    }

    /** A PEM file of a certificate authority {@code keytool} makes. */
    private static Path authority(Path folder) throws Exception {
        Path store = folder.resolve("ca.p12");
        Path pem = folder.resolve("ca.pem");
        keytool(
                "-genkeypair",
                "-alias",
                "ca",
                "-keyalg",
                "EC",
                "-dname",
                "CN=Codegen Test CA",
                "-validity",
                "2",
                "-ext",
                "bc:c",
                "-keystore",
                store.toString(),
                "-storepass",
                "changeit");
        keytool(
                "-exportcert",
                "-rfc",
                "-alias",
                "ca",
                "-keystore",
                store.toString(),
                "-storepass",
                "changeit",
                "-file",
                pem.toString());
        return pem;
    }

    /**
     * {@code --help} prints the usage and exits with 0 without connecting, beside every option the command takes, and
     * checks neither the options the command requires nor the environment, so {@code --help} alone, or beside a
     * malformed {@code MNEMIC_URL} or {@code MNEMIC_TLS_FINGERPRINT}, prints the help (the conventions' code
     * generation).
     */
    @Test
    void helpPrintsTheUsageAndExitsWithZero(@TempDir Path folder) throws Exception {
        String pem = authority(folder).toString();
        Map<String, String> malformed = Map.of("MNEMIC_URL", "", "MNEMIC_TLS_FINGERPRINT", "00");
        for (List<String> args : List.of(
                List.of("-h"),
                List.of("--help"),
                List.of("--url", REFUSING, "--out", OUT, "--help"),
                List.of("--help", "--url", REFUSING, "--out", OUT, "--check"),
                List.of("--help", "--fingerprint", FINGERPRINT),
                List.of("--help", "--url", "tcps://sa:pw@127.0.0.1:1/shop", "--ca-file", pem),
                List.of("--help", "--collection", "[Shop].[Orders]", "--namespace", "Shop", "--database", "shop"),
                List.of("--help", "--out", "src/main/java/app/{database}.java"),
                List.of("--help", "--package", "com.example.shop"))) {
            for (Map<String, String> environment : List.of(Map.<String, String>of(), malformed)) {
                Ran ran = run(args, environment);
                assertEquals(0, ran.code(), args + " " + environment + ": " + ran.err());
                assertTrue(ran.out().startsWith("Usage: mnemic-codegen --url"), ran.out());
                assertEquals("", ran.err(), args.toString());
            }
        }
    }

    /**
     * An option given beside {@code --help} that the command refuses wins over it: an unknown option, one given without
     * its value, or one whose value is malformed, alone or with the others given, exits with 2 as it would without
     * {@code --help}, and prints no help on standard output.
     */
    @Test
    void anOptionTheCommandRefusesWinsOverHelp(@TempDir Path folder) throws Exception {
        String pem = authority(folder).toString();
        for (List<String> args : List.of(
                List.of("--bogus", "--help"),
                List.of("--help", "--bogus"),
                List.of("--help", "stray"),
                List.of("--help", "--out"),
                List.of("--out", "--help"),
                List.of("--help=yes"),
                List.of("--help", "--check=yes"),
                List.of("--help", "--url="),
                List.of("--help", "--url", "http://h/db"),
                List.of("--help", "--url", "tcp://sa:pw@h:1/"),
                List.of("--help", "--out="),
                List.of("--help", "--out", "Shop.txt"),
                List.of("--help", "--out", "Shop.java"),
                List.of("--help", "--package", "1shop"),
                List.of("--help", "--package="),
                List.of("--help", "--fingerprint", "nope"),
                List.of("--help", "--fingerprint="),
                List.of("--help", "--url", "tcp://sa:pw@h:1/db", "--fingerprint", FINGERPRINT),
                List.of("--help", "--url", "tcp://sa:pw@h:1/db", "--ca-file", pem),
                List.of("--help", "--fingerprint", FINGERPRINT, "--ca-file", pem),
                List.of("--help", "--url", "tcps://sa:pw@h:1/db?fingerprint=" + FINGERPRINT, "--ca-file", pem),
                List.of("--help", "--url", "tcps://sa:pw@h:1/db?fingerprint=" + FINGERPRINT, "--fingerprint", OTHER),
                List.of("--help", "--ca-file", folder.resolve("missing.pem").toString()),
                List.of("--help", "--ca-file="),
                List.of("--help", "--collection", "Shop.Products"),
                List.of("--help", "--namespace", "　"),
                List.of("--help", "--database", " "),
                List.of("--help", "--out", OUT, "--database", "a", "--database", "b"))) {
            Ran ran = run(args, Map.of());
            assertEquals(2, ran.code(), args + ": " + ran.err());
            assertEquals("", ran.out(), args.toString());
            assertTrue(!ran.err().isEmpty(), args.toString());
        }
    }

    @Test
    void aServerThatCannotBeReachedExitsWithOne() throws Exception {
        int port;
        try (ServerSocket free = new ServerSocket(0)) {
            port = free.getLocalPort();
        }
        Ran ran = run(List.of("--out", OUT), Map.of("MNEMIC_URL", "tcp://sa:pw@127.0.0.1:" + port + "/shop"));
        assertEquals(1, ran.code(), ran.err());
        assertTrue(ran.err().startsWith("mnemic-codegen: Could not connect"), ran.err());
    }

    @Test
    void theCaFilesAuthoritiesAreTrustedBesidesThePlatforms(@TempDir Path folder) throws Exception {
        Path pem = authority(folder);
        List<X509Certificate> trusted = Main.trusted(pem);
        TrustManagerFactory platform = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm());
        platform.init((KeyStore) null);
        X509Certificate[] issuers = ((X509TrustManager) platform.getTrustManagers()[0]).getAcceptedIssuers();
        assertTrue(issuers.length > 0, "the platform trusts some authorities");
        assertTrue(trusted.containsAll(List.of(issuers)), "the platform's authorities stay trusted");
        assertEquals(issuers.length + 1, trusted.size());
        assertTrue(trusted.stream()
                .anyMatch(each -> each.getSubjectX500Principal().getName().equals("CN=Codegen Test CA")));
        Ran empty = run(
                List.of(
                        "--url",
                        "tcps://sa:pw@127.0.0.1:1/shop",
                        "--out",
                        OUT,
                        "--ca-file",
                        folder.resolve("none.pem").toString()),
                Map.of());
        assertEquals(2, empty.code(), empty.err());
        assertTrue(empty.err().startsWith("mnemic-codegen: --ca-file: "), empty.err());
    }

    private static void keytool(String... args) throws Exception {
        List<String> command = new java.util.ArrayList<>();
        command.add(Path.of(System.getProperty("java.home"), "bin", "keytool").toString());
        command.addAll(List.of(args));
        Process process = new ProcessBuilder(command).redirectErrorStream(true).start();
        String output = new String(process.getInputStream().readAllBytes(), StandardCharsets.UTF_8);
        assertTrue(process.waitFor(60, TimeUnit.SECONDS), "keytool finished");
        assertEquals(0, process.exitValue(), output);
        assertTrue(Files.exists(Path.of(args[args.length - 1])) || !args[0].equals("-exportcert"), output);
    }

    /** Another database replaces the URL's path and keeps its fingerprint, which trusts the server for it too. */
    @Test
    void anotherDatabaseReplacesTheUrlsPathAndKeepsItsFingerprint() {
        assertEquals("tcp://h:5150/other", Main.withDatabase("tcp://h:5150/shop", "other"));
        assertEquals("tcps://a:b@h/two%20words", Main.withDatabase("tcps://a:b@h", "two words"));
        String query = "?fingerprint=" + FINGERPRINT;
        assertEquals("tcps://h/other" + query, Main.withDatabase("tcps://h/shop" + query, "other"));
        assertEquals("tcps://h/other" + query, Main.withDatabase("tcps://h/" + query, "other"));
        assertEquals("tcps://a:b@h:1/two%20words" + query, Main.withDatabase("tcps://a:b@h:1" + query, "two words"));
    }
}
