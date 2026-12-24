// SPDX-License-Identifier: Apache-2.0
package io.mnemic.guide;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;
import static org.junit.jupiter.api.Assertions.fail;

import io.mnemic.client.Connection;
import io.mnemic.client.Mnemic;
import io.mnemic.client.MqlNames;
import io.mnemic.client.Row;
import io.mnemic.client.ServerException;
import io.mnemic.client.Statement;
import io.mnemic.client.internal.protocol.MqlText;
import io.mnemic.client.internal.transport.ConnectionUrl;
import io.mnemic.client.testing.Servers;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.IOException;
import java.io.PrintStream;
import java.net.URISyntaxException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.HashSet;
import java.util.HexFormat;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Objects;
import java.util.Optional;
import java.util.Set;
import java.util.concurrent.Callable;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.TimeUnit;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
import java.util.stream.Stream;
import javax.tools.JavaCompiler;
import javax.tools.ToolProvider;
import org.junit.jupiter.api.DynamicTest;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.TestFactory;
import org.opentest4j.AssertionFailedError;

/**
 * The Java guide's examples, run as written against the TLS test server, as a reader runs them. The guide's pages are
 * the README and the pages its {@code ## Pages} list links, in that order: a page of the folder the list does not link
 * fails, as does a listed page the folder lacks. Every page runs on one database, which the README finds empty, as the
 * quickstart's {@code shop} is: the README creates the sample database, and each later page runs on what the pages
 * before it left. Only the README migrates it, and a guide's collections must be those of the manual's sample database,
 * {@code MqlReference/sample-database.md}, compared collection by collection with {@code DESCRIBE COLLECTION}. Once
 * every page ran, every page after the README runs a second time, on what the first run left, and must print what it
 * printed the first time, as a reader who runs an example again finds. After every program of a page after the
 * README, the database is what the README made, its catalog, its rows without their {@code Meta} and its temporal
 * versions valid now or later with their validity ({@link #state}), so a program that changes it puts back what it
 * changed (STYLE.md rule 18). A {@code powershell} block is its shell block's twin, which runs in its place.
 *
 * <p>A fence's language is the first word of its info string, and a word the test cannot classify fails with the page
 * and line. Every program runs in a Gradle project, with this build's Gradle. A page that holds a block titled
 * {@code build.gradle.kts}, as the README does, is a project of its own: its blocks titled {@code settings.gradle.kts}
 * and {@code build.gradle.kts} are written into an empty folder, each program is written there as its title names it,
 * and each {@code gradle --quiet run} builds and runs it. Every other page runs in the README's project: the README's
 * build files, with each block of build lines the page adds, a {@code kotlin} block without a title or a {@code main},
 * and each of its programs is compiled against the class path that project resolves and run on it. A project's
 * {@code build.gradle.kts} resolves this build's artifacts from a Maven repository of this build's own before Maven
 * Central, at this build's version, and nothing else of it changes: an init script holds javac to
 * {@code -Xlint:all -Werror} and the Kotlin compiler to warnings as errors, and a build script's warning or a Gradle
 * deprecation fails the run.
 *
 * <p>A page runs as a reader's terminal runs it, in a folder of its own, so a program finds the files that its page's
 * commands and programs made there and no other. A program gets the variables of that terminal: {@code MNEMIC_URL},
 * which the quickstart sets, here the database on the TLS server with that server's fingerprint, and those that a shell
 * block of the page set before it, where the quickstart's user and password stand for the TLS server's. A program that
 * connects with a URL written into it fails, and so does one that reads a variable no block before it sets. A shell
 * block's commands run, or the test mirrors them, and any other command fails, unless its block is marked
 * {@code no-run}, which a reader is shown and the test never runs: {@code export} and {@code $env:} set a variable,
 * {@code keytool} runs as the test's JDK holds it, and a {@code java -jar mnemic-codegen-<version>-standalone.jar}
 * line runs the generator, this build's standalone jar in its place, once a block before it downloads the jar. A
 * generated file's block is compared with the file the command wrote, which the programs after it compile against,
 * and a {@code gradle --quiet <task>} line runs that task in the page's project.
 *
 * <p>A {@code text} block after a paragraph that ends "It prints:" is compared with what the page's last program or
 * command printed on standard output, by the grammar of the manual's {@code .tooling/STYLE.md}, "What an output
 * matches", and every program shows its output. The harness's own tests run it on the guides of the
 * {@code guide-fixtures} resources and the output grammar on the walkthrough's {@code placeholders.md}.
 */
class GuideTest {
    private static final Pattern FENCE = Pattern.compile("(?ms)^```(\\w*)([^\\n]*)\\n(.*?)^```$");
    private static final Pattern TITLE = Pattern.compile("(?:^|\\s)title=\"([^\"]+)\"(?:\\s|$)");
    /** A page of the README's {@code ## Pages} list: an item that begins with a link to a page of the folder. */
    private static final Pattern LISTED = Pattern.compile("^[-*] \\[[^\\]\\n]+\\]\\(([^)\\s/#]+\\.md)\\)");

    private static final Pattern CLASS = Pattern.compile("(?m)^public (?:final )?class (\\w+)");
    private static final Pattern PACKAGE = Pattern.compile("(?m)^package ([\\w.]+);");
    private static final Pattern PRINTS = Pattern.compile("System\\.out\\.print|\\bprintln\\(");
    /** The file a Java program's title names, and the class it is named after. */
    private static final Pattern JAVA_PROGRAM = Pattern.compile("^src/main/java/(\\w+)\\.java$");
    /** The file a Kotlin program's title names in a Kotlin project. */
    private static final Pattern KOTLIN_PROGRAM = Pattern.compile("^src/main/kotlin/\\w+\\.kt$");

    private static final Pattern GENERATED =
            Pattern.compile("^// Generated by mnemic-codegen from Mnemic \\S+: database '\\w+', schema level \\d+\\.$");
    /** A line that runs the generator by the name of the standalone jar a release publishes, and its arguments. */
    private static final Pattern CODEGEN =
            Pattern.compile("^java -jar (mnemic-codegen-\\d+\\.\\d+\\.\\d+-standalone\\.jar)(?: (.*))?$");
    /** A command that downloads the generator's standalone jar, by a URL that ends in the jar's name. */
    private static final Pattern DOWNLOAD =
            Pattern.compile("\\bhttps?://\\S+/(mnemic-codegen-\\d+\\.\\d+\\.\\d+-standalone\\.jar)(?:\\s|$)");
    /** A Gradle command of a page: one task of the page's project, with only what its program prints. */
    private static final Pattern GRADLE = Pattern.compile("^gradle --quiet ([\\w:-]+)$");
    /** The README's run command, which builds its project and runs the program it holds. */
    private static final String RUN = "gradle --quiet run";
    /** A shell line that sets a variable for the commands and programs after it, in bash and in PowerShell. */
    private static final List<Pattern> SETS_VARIABLE = List.of(
            Pattern.compile("^export ([A-Za-z_]\\w*)=(.*)$"), Pattern.compile("^\\$env:([A-Za-z_]\\w*)\\s*=\\s*(.*)$"));
    /** A variable a program reads by its name. */
    private static final Pattern READS_VARIABLE = Pattern.compile("\\bSystem\\.getenv\\(\\s*\"(\\w+)\"\\s*\\)");
    /** The variable every program reads, which the quickstart sets for the whole guide. */
    private static final String MNEMIC_URL = "MNEMIC_URL";
    /** The command that makes keys and certificates, which every JDK holds. */
    private static final String KEYTOOL = "keytool ";
    /** The quickstart's server URL in its shell blocks, without the query that holds the fingerprint. */
    private static final Pattern SERVER_URL = Pattern.compile("tcps?://[^\\s\"'?]+");
    /** A connection URL written into a command, which connects through MNEMIC_URL instead. */
    private static final Pattern LITERAL_URL = Pattern.compile("[\"' =]tcps?://");
    /** A call that opens a connection or a pool from a URL written into the call. */
    private static final Pattern CONNECTS_LITERALLY = Pattern.compile("\\b(?:connect|pool)\\(\\s*\"tcps?://");
    /** A variable that a URL written into the program is assigned to. */
    private static final Pattern URL_VARIABLE = Pattern.compile("\\b(\\w+)\\s*=\\s*\"tcps?://");
    /** The client's coordinate in a build file, its version the one a release publishes. */
    private static final Pattern CLIENT_COORDINATE = Pattern.compile("io\\.mnemic:mnemic-client:\\d+\\.\\d+\\.\\d+");
    /** The coordinate of an artifact of this build, its version the one a release publishes. */
    private static final Pattern OWN_COORDINATE = Pattern.compile("io\\.mnemic:(mnemic-[\\w-]+):\\d+\\.\\d+\\.\\d+");
    /** A dependency's coordinate in a build file, {@code group:artifact:version} in quotes. */
    private static final Pattern COORDINATE = Pattern.compile("\"[\\w.-]+:[\\w.-]+:[\\w.-]+(?::[\\w.-]+)?\"");

    /** The fences whose generator and Gradle lines run, and the fences shown and never run. */
    private static final Set<String> SHELLS = Set.of("shell", "bash", "sh", "powershell", "pwsh");
    /** The fences of a shell block's PowerShell twin, which the walkthrough runs and the shell block runs in place of. */
    private static final Set<String> TWINS = Set.of("powershell", "pwsh");
    /**
     * The fixtures whose README the harness holds to the fixtures' sample database, {@code
     * guide-fixtures/MqlReference/sample-database.md}, as it holds the guide's README to the manual's.
     */
    private static final Set<String> SAMPLED_FIXTURES = Set.of("catalog-differs");

    private static final Set<String> SHOWN = Set.of("text", "sql", "json", "toml", "xml", "yaml");
    /** The titles of the blocks written into the working folder. */
    private static final Set<String> PROJECT_FILES = Set.of("settings.gradle.kts", "build.gradle.kts", "pom.xml");
    /**
     * What an output block's placeholders stand for inside a line, as STYLE.md writes them: a digit is an ASCII digit,
     * {@code [0-9]}.
     */
    private static final Map<String, String> PLACEHOLDERS = Map.of(
            "<uuid>", "[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}",
            "<instant>",
                    "[0-9]{4}-[0-9]{2}-[0-9]{2}[T ][0-9]{2}:[0-9]{2}(?::[0-9]{2}(?:[.,][0-9]+)?)?"
                            + "(?: ?(?:Z|UTC|[+-][0-9]{2}(?::?[0-9]{2})?))*(?:\\[[^\\]]+\\])?",
            "<n>", "-?[0-9]+(?:\\.[0-9]+)?",
            "<hex>", "[0-9A-Fa-f]+",
            "<fingerprint>", "[0-9A-Fa-f]{64}");

    private static final Pattern PLACEHOLDER = Pattern.compile("<uuid>|<instant>|<n>|<hex>|<fingerprint>");

    /** The columns of a collection's {@code DESCRIBE COLLECTION} row that its data, not its schema, decides. */
    private static final Set<String> NOT_SCHEMA = Set.of("CollectionId", "DocumentCount", "NextAutoIncrementId");

    /** How long one example or command may run. */
    private static final long LIMIT_MINUTES = 3;

    /**
     * The class paths each project resolved, by its build files' text, so the pages that run in one project, and each
     * page's second run, ask Gradle once.
     */
    private static final Map<String, ClassPath> RESOLVED = new ConcurrentHashMap<>();

    /**
     * One fenced block of a page: its language, the file its title names, its text, the line it opens on, the heading
     * of the {@code ##} section it stands in, whether it shows what a program prints, a {@code text} block after a
     * paragraph that ends "It prints:", and whether it is marked {@code no-run}, shown and never run.
     */
    private record Block(
            String language, String title, String code, int line, String section, boolean output, boolean noRun) {
        /** Whether the block is a program the guide test compiles and runs. */
        boolean program() {
            return (language.equals("java") && !code.startsWith("// Generated by mnemic-codegen"))
                    || (language.equals("kotlin") && code.contains("fun main("));
        }

        /** Whether the block is a build's lines, which a page adds to a build: a kotlin block without title or main. */
        boolean buildLines() {
            return language.equals("kotlin") && title.isEmpty() && !code.contains("fun main(");
        }

        /** Whether the block is written into the working folder as a project's build file. */
        boolean projectFile() {
            return PROJECT_FILES.contains(
                    Path.of(title.isEmpty() ? "." : title).getFileName().toString());
        }

        /** Whether the block is a shell block that holds the run command. */
        boolean runs() {
            return shell() && commands(code, language).contains(RUN);
        }

        /** Whether the block is a shell block whose commands the test checks: one not marked no-run. */
        boolean shell() {
            return SHELLS.contains(language) && !noRun;
        }

        /** Whether the block is a shell block's PowerShell twin, which the shell block runs in place of. */
        boolean twin() {
            return TWINS.contains(language);
        }
    }

    /** A page and its blocks. */
    private record Page(String name, List<Block> blocks) {
        boolean readme() {
            return name.equals("README.md");
        }

        /** Whether the page is a Gradle project of its own, a page that holds a block titled build.gradle.kts. */
        boolean project() {
            return blocks.stream().anyMatch(block -> block.title().equals("build.gradle.kts"));
        }
    }

    /** What each database the README made held once it ran, or once a migration ran since, by the database. */
    private static final Map<String, List<String>> MADE = new ConcurrentHashMap<>();

    /** What a project's main source set compiles against and runs on, each a class path. */
    private record ClassPath(String compile, String runtime) {}

    private static String property(String name) {
        String value = System.getProperty(name);
        if (value == null || value.isBlank()) {
            fail("The build sets " + name + "; run the guide through ./gradlew :guide:integrationTest.");
        }
        return value;
    }

    private static Path guide() {
        return Path.of(property("mnemic.guide.dir")).toAbsolutePath();
    }

    /** The manual the guide belongs to: the guide is its {@code Clients/Java} folder. */
    private static Path manual() {
        return guide().getParent().getParent();
    }

    private static Path fixture(String name) throws URISyntaxException {
        return Path.of(Objects.requireNonNull(GuideTest.class.getResource("/guide-fixtures/" + name + "/README.md"))
                        .toURI())
                .getParent();
    }

    @TestFactory
    Stream<DynamicTest> theGuideRunsAsWritten() {
        Path folder = guide();
        List<Page> pages = read(folder);
        Page readme = pages.getFirst();
        theInstallBlockIsTheProjects(readme);
        String database = Servers.unique("guide_shop");
        String sample = database + "_sample";
        // The pages run one after another on one database, as a reader runs them, so a page runs only once every page
        // before it passed; then every page after the README runs again, and the last test drops the database.
        List<DynamicTest> tests = new ArrayList<>();
        List<String> failed = new ArrayList<>();
        for (Page page : pages) {
            tests.add(DynamicTest.dynamicTest(
                    page.name(),
                    () -> after(failed, page.name(), () -> {
                        run(page, readme, database);
                        if (page.readme()) {
                            theCatalogIsTheSampleDatabases(manual(), database, sample);
                            MADE.put(database, state(database));
                        }
                    })));
        }
        for (Page page : pages.subList(1, pages.size())) {
            String name = page.name() + ", run again";
            tests.add(DynamicTest.dynamicTest(name, () -> after(failed, name, () -> again(page, readme, database))));
        }
        tests.add(DynamicTest.dynamicTest(
                "the guide's databases are dropped", () -> dropSecure(List.of(database, sample))));
        return tests.stream();
    }

    /** A step of the guide that runs on what the steps before it left, so it fails unrun once one of them failed. */
    private interface Step {
        void run() throws Exception;
    }

    private static void after(List<String> failed, String name, Step step) throws Exception {
        if (!failed.isEmpty()) {
            fail(name + " did not run: it runs on what " + failed.getFirst() + " leaves, which failed");
        }
        try {
            step.run();
        } catch (Throwable failure) {
            failed.add(name);
            throw failure;
        }
    }

    /** Runs a page a second time, on what the guide left, as a reader who runs its examples again does. */
    private static void again(Page page, Page readme, String database) throws Exception {
        try {
            run(page, readme, database);
        } catch (AssertionFailedError failure) {
            throw new AssertionFailedError(
                    page.name() + ", run again on what the guide left: " + failure.getMessage(), failure);
        }
    }

    @Test
    void theQuickstartSetsMnemicUrl() throws IOException {
        Path quickstart = manual().resolve("quickstart.md");
        List<Block> blocks =
                blocks("quickstart.md", Files.readString(quickstart).replace("\r\n", "\n"), false);
        assertTrue(
                blocks.stream()
                        .filter(block -> SHELLS.contains(block.language()))
                        .anyMatch(block -> block.code().contains("MNEMIC_URL=")
                                || block.code().contains("$env:MNEMIC_URL")),
                "quickstart.md: no shell block sets MNEMIC_URL, which every program of the guide reads");
    }

    @Test
    void theHarnessRunsAGuideThatUsesEveryMechanism() throws Exception {
        assertEquals(List.of("README.md", "listed.md", "project.md"), runGuide(fixture("passes")));
    }

    @TestFactory
    Stream<DynamicTest> theHarnessFailsAGuideAtItsFault() {
        return Stream.of(
                        List.of(
                                "unknown-fence",
                                "README.md:13: the fence's first word, 'golang', names no language the guide test reads"),
                        List.of(
                                "output-mismatch",
                                "README.md:42: the output block is not what the block on line 36 printed"),
                        List.of("unlisted-page", "stray.md:1: README.md's \"## Pages\" list does not link this page"),
                        List.of(
                                "missing-page",
                                "README.md:7: the \"## Pages\" list links absent.md, which is missing from"),
                        List.of("literal-url", "listed.md:3: the program connects with a URL written into it"),
                        List.of("missing-output", "listed.md:3: the program shows no output"),
                        List.of("page-migration", "listed.md:3: only the README migrates the guide's database"),
                        List.of("unrun-program", "README.md:25: the program is never run"),
                        List.of("untitled-program", "listed.md:3: the program's fence does not name its file"),
                        List.of(
                                "kotlin-without-build",
                                "listed.md:3: the Kotlin program has no Kotlin build to run in"),
                        List.of(
                                "unfetched-jar",
                                "listed.md:5: the page runs mnemic-codegen-1.0.0-standalone.jar before any block"
                                        + " downloads it"),
                        List.of(
                                "missing-dependency",
                                "listed.md:3: the program does not compile in the README's project with the build"
                                        + " lines its page adds"),
                        List.of(
                                "unstable-rerun",
                                "listed.md, run again on what the guide left: listed.md:24: the output block is not"
                                        + " what the block on line 3 printed"),
                        List.of(
                                "cuts-validity",
                                "listed.md:3: the program leaves the sample database other than the README made it",
                                "[Fixture].[Rates] row"),
                        List.of(
                                "catalog-differs",
                                "README.md: the collections the README creates are not those of sample-database.md's"
                                        + " setup script"),
                        List.of(
                                "twin-differs",
                                "listed.md:9: a PowerShell block after a shell block is its twin and shows its commands,"
                                        + " but this one differs from the shell block on line 5"),
                        List.of(
                                "leaves-change",
                                "listed.md:3: the program leaves the sample database other than the README made it",
                                "+ [Fixture].[Notes] row {Id=1}"),
                        List.of(
                                "deprecated-build",
                                "listed.md:9: the project does not build with the build lines its page adds",
                                "is deprecated"),
                        List.of("lint-warning", "README.md:40: ", "warnings found and -Werror specified"),
                        List.of(
                                "unset-variable",
                                "listed.md:3: the program reads SHOP_DB_USER, which no block of the page sets before"
                                        + " it"),
                        List.of("unmade-file", "listed.md:3: ", "NoSuchFileException: authority.pem"),
                        List.of(
                                "unknown-command",
                                "listed.md:5: openssl req -x509 -newkey ec -subj /CN=shop-app is a command the guide"
                                        + " test neither runs nor mirrors"),
                        List.of(
                                "unmirrored-variables",
                                "listed.md:3: the block sets MNEMIC_URL, which the quickstart sets for every program",
                                "expanded.md:3: the value of SHOP_DB_PASSWORD expands a variable"))
                .map(each -> DynamicTest.dynamicTest(each.getFirst(), () -> {
                    AssertionFailedError failure =
                            assertThrows(AssertionFailedError.class, () -> runGuide(fixture(each.getFirst())));
                    String message = Objects.requireNonNullElse(failure.getMessage(), "");
                    for (String expected : each.subList(1, each.size())) {
                        assertTrue(message.contains(expected), message);
                    }
                    System.out.println(each.getFirst() + " fails as it should: "
                            + message.lines().findFirst().orElse(""));
                }));
    }

    /**
     * The output grammar of STYLE.md's "What an output matches", which owns it, on the walkthrough's fixture page
     * {@code placeholders.md}: its first section's output matches by every form the grammar names, and each later
     * section's fails at the one line the grammar refuses. A carriage return inside a line of a page stays part of the
     * line, which a page the test writes holds, since a checkout may rewrite a page's line ends.
     */
    @TestFactory
    Stream<DynamicTest> theOutputGrammarIsStyleMds() throws IOException {
        Path page = manual().resolve(".tooling/walkthrough/fixtures/pages/placeholders.md");
        List<Block> blocks = blocks("placeholders.md", Files.readString(page).replace("\r\n", "\n"), false);
        List<DynamicTest> cases = new ArrayList<>();
        for (int index = 0; index + 1 < blocks.size(); index++) {
            Block command = blocks.get(index);
            Block shown = blocks.get(index + 1);
            if (!command.language().equals("bash") || !shown.output()) {
                continue;
            }
            boolean matches = cases.isEmpty();
            cases.add(DynamicTest.dynamicTest(
                    command.section(),
                    () -> assertEquals(
                            matches,
                            printedAs(shown.code(), printedBy(command)),
                            "placeholders.md:" + shown.line() + ": " + command.section()
                                    + (matches ? " matches by every form" : " is refused by one line")
                                    + " of STYLE.md's output grammar")));
        }
        assertTrue(cases.size() > 1, "placeholders.md holds no cases of the output grammar");
        cases.add(DynamicTest.dynamicTest("a carriage return inside a line of the page", () -> {
            assertTrue(printedAs("carriage before\rcarriage after\n", "carriage before\rcarriage after\r\n"));
            assertFalse(printedAs("carriage before\rcarriage after\n", "carriage before\ncarriage after\n"));
            assertFalse(printedAs("carriage before\ncarriage after\n", "carriage before\rcarriage after\n"));
        }));
        return cases.stream();
    }

    /**
     * What a block of the walkthrough's fixture page prints, read by the three commands it uses: {@code cat} of a
     * quoted here-document, {@code echo} of a single-quoted word and {@code printf} of one with {@code \n}, {@code \t},
     * {@code \r}, {@code \f}, {@code \v}, {@code \0} and {@code \\}.
     */
    private static String printedBy(Block block) {
        StringBuilder printed = new StringBuilder();
        List<String> lines = block.code().lines().toList();
        for (int index = 0; index < lines.size(); index++) {
            String line = lines.get(index);
            if (line.equals("cat <<'EOF'")) {
                for (index++; !lines.get(index).equals("EOF"); index++) {
                    printed.append(lines.get(index)).append('\n');
                }
            } else if (line.startsWith("echo '") && line.endsWith("'")) {
                printed.append(line, 6, line.length() - 1).append('\n');
            } else if (line.startsWith("printf '") && line.endsWith("'")) {
                String format = line.substring(8, line.length() - 1);
                for (int at = 0; at < format.length(); at++) {
                    char each = format.charAt(at);
                    if (each != '\\') {
                        printed.append(each);
                        continue;
                    }
                    char escaped = format.charAt(++at);
                    printed.append(
                            switch (escaped) {
                                case 'n' -> '\n';
                                case 't' -> '\t';
                                case 'r' -> '\r';
                                case 'f' -> '\f';
                                case 'v' -> (char) 0x0B;
                                case '0' -> '\0';
                                case '\\' -> '\\';
                                default ->
                                    throw new AssertionFailedError("placeholders.md:" + block.line() + ": printf's \\"
                                            + escaped + " is no escape the matrix test reads");
                            });
                }
            } else {
                fail("placeholders.md:" + block.line() + ": a command the matrix test does not read: " + line);
            }
        }
        return printed.toString();
    }

    /**
     * Runs every page of a guide on a database of its own, then every page after the README again, and drops the
     * database; the pages it ran.
     */
    private static List<String> runGuide(Path folder) throws Exception {
        List<Page> pages = read(folder);
        Page readme = pages.getFirst();
        String database = Servers.unique("guide_fixture");
        String sample = database + "_sample";
        try {
            for (Page page : pages) {
                run(page, readme, database);
                if (page.readme()) {
                    if (SAMPLED_FIXTURES.contains(folder.getFileName().toString())) {
                        theCatalogIsTheSampleDatabases(folder.getParent(), database, sample);
                    }
                    MADE.put(database, state(database));
                }
            }
            for (Page page : pages.subList(1, pages.size())) {
                again(page, readme, database);
            }
        } finally {
            dropSecure(List.of(database, sample));
        }
        return pages.stream().map(Page::name).toList();
    }

    /**
     * A guide's pages and their blocks, in the order they run, refused before anything runs where a page breaks a rule
     * the guide test holds every page to: a page its list lacks or a listed page the folder lacks, a fence it cannot
     * read, and a block that breaks a rule {@link #check} names, the first such block of every page in one failure.
     */
    private static List<Page> read(Path folder) {
        List<Page> pages = new ArrayList<>();
        for (String name : pages(folder)) {
            String text;
            try {
                text = Files.readString(folder.resolve(name)).replace("\r\n", "\n");
            } catch (IOException failure) {
                throw new AssertionFailedError("The guide's page " + name + " cannot be read", failure);
            }
            pages.add(new Page(name, blocks(name, text, true)));
        }
        List<String> broken = new ArrayList<>();
        for (Page page : pages) {
            try {
                check(page, pages.getFirst());
                theTwinsMirrorTheirShellBlocks(page);
            } catch (AssertionFailedError failure) {
                broken.add(failure.getMessage());
            }
        }
        if (!broken.isEmpty()) {
            fail(String.join("\n", broken));
        }
        return pages;
    }

    /**
     * Refuses a page that breaks a rule a block's text shows, before anything runs: a command {@link #checkCommand}
     * refuses, a program that connects with a URL written into it, reads a variable no block before it sets or
     * migrates outside the README, a Kotlin program on a page without a Kotlin build, a program whose fence does not
     * name its file, a program of a project the project never runs, a program that shows no output, a build's lines a
     * project page shows that its build file lacks, and a page that runs in the README's project when the README has
     * none.
     */
    private static void check(Page page, Page readme) {
        String name = page.name();
        List<Block> blocks = page.blocks();
        boolean project = page.project();
        Block projectBuild = null;
        Set<String> downloaded = new HashSet<>();
        Set<String> set = new HashSet<>();
        for (int index = 0; index < blocks.size(); index++) {
            Block block = blocks.get(index);
            String where = name + ":" + block.line();
            if (block.title().equals("build.gradle.kts")) {
                projectBuild = block;
            }
            if (SHELLS.contains(block.language())) {
                for (String line : commands(block.code(), block.language())) {
                    Matcher download = DOWNLOAD.matcher(line);
                    if (download.find()) {
                        downloaded.add(download.group(1));
                    }
                    if (block.shell()) {
                        checkCommand(where, line, downloaded, set);
                    }
                }
            }
            if (!block.program()) {
                continue;
            }
            if (connectsLiterally(block.code())) {
                fail(where + ": the program connects with a URL written into it; read MNEMIC_URL instead (STYLE.md"
                        + " rule 16):\n" + block.code());
            }
            Matcher reads = READS_VARIABLE.matcher(block.code());
            while (reads.find()) {
                if (!reads.group(1).equals(MNEMIC_URL) && !set.contains(reads.group(1))) {
                    fail(where + ": the program reads " + reads.group(1) + ", which no block of the page sets before"
                            + " it, so a reader's terminal has no such variable: set it in a shell block first");
                }
            }
            if (!page.readme() && block.code().contains("BEGIN MIGRATION")) {
                fail(where + ": only the README migrates the guide's database, which every page shares (STYLE.md"
                        + " rule 15)");
            }
            boolean kotlin = block.language().equals("kotlin");
            if (kotlin && !project) {
                fail(where + ": the Kotlin program has no Kotlin build to run in: give its page a build.gradle.kts of"
                        + " its own that compiles Kotlin, as the README's compiles Java");
            }
            Matcher javaTitle = JAVA_PROGRAM.matcher(block.title());
            if (kotlin ? !KOTLIN_PROGRAM.matcher(block.title()).matches() : !javaTitle.matches()) {
                fail(where + ": the program's fence does not name its file, "
                        + (kotlin ? "title=\"src/main/kotlin/<File>.kt\"" : "title=\"src/main/java/<Class>.java\"")
                        + " (STYLE.md rule 16)");
            }
            Matcher declared = CLASS.matcher(block.code());
            if (!kotlin && (!declared.find() || !declared.group(1).equals(javaTitle.group(1)))) {
                fail(where + ": the program is not the public class " + javaTitle.group(1) + " its title names");
            }
            boolean shown = false;
            boolean ran = false;
            for (Block after : blocks.subList(index + 1, blocks.size())) {
                if (after.program()) {
                    break;
                }
                ran |= after.runs();
                if (after.output()) {
                    shown = true;
                    break;
                }
            }
            if (project) {
                if (projectBuild == null) {
                    fail(where + ": the program comes before the build.gradle.kts of its project");
                }
                if (!ran) {
                    fail(where + ": the program is never run: follow it with a block that holds " + RUN);
                }
            }
            if (!shown) {
                fail(where + ": the program shows no output: follow it with \"It prints:\" and a text block of what it"
                        + " prints (STYLE.md rule 17)");
            }
        }
        if (project) {
            Block build = Objects.requireNonNull(projectBuild);
            List<String> lines = build.code().lines().map(String::strip).toList();
            for (Block shown : blocks.stream().filter(Block::buildLines).toList()) {
                for (String line : shown.code().lines().map(String::strip).toList()) {
                    if (COORDINATE.matcher(line).find() && !lines.contains(line)) {
                        fail(name + ":" + shown.line() + ": the build.gradle.kts on line " + build.line()
                                + " does not hold the block's line " + line);
                    }
                }
            }
        } else if (blocks.stream().anyMatch(block -> block.program() || block.buildLines()) && !readme.project()) {
            fail(name + ": the page runs in the README's project, and the README gives no build.gradle.kts");
        }
    }

    /**
     * Refuses a command of a shell block the test runs that a reader could not follow as the test runs it: a generator
     * command that connects with a URL written into it, or that runs a jar no block before it downloaded; a variable set
     * when it is {@code MNEMIC_URL}, which the quickstart sets, or to a value that expands another variable; and any
     * command the test neither runs nor mirrors. A variable the line sets joins those set.
     */
    private static void checkCommand(String where, String line, Set<String> downloaded, Set<String> set) {
        Matcher codegen = CODEGEN.matcher(line);
        Optional<Matcher> variable = setsVariable(line);
        if (codegen.matches()) {
            if (LITERAL_URL.matcher(line).find()) {
                fail(where + ": the command connects with a URL written into it; MNEMIC_URL holds the database's URL"
                        + " (STYLE.md rule 16): " + line);
            }
            if (!downloaded.contains(codegen.group(1))) {
                fail(where + ": the page runs " + codegen.group(1) + " before any block downloads it, so a reader who"
                        + " follows the page has no such file: " + line);
            }
        } else if (variable.isPresent()) {
            String name = variable.get().group(1);
            if (name.equals(MNEMIC_URL)) {
                fail(where + ": the block sets MNEMIC_URL, which the quickstart sets for every program of the guide");
            }
            if (variable.get().group(2).contains("$")) {
                fail(where + ": the value of " + name + " expands a variable, which the guide test does not mirror: "
                        + line);
            }
            set.add(name);
        } else if (!line.isEmpty()
                && !line.startsWith("#")
                && !GRADLE.matcher(line).matches()
                && !line.startsWith(KEYTOOL)) {
            fail(where + ": " + line + " is a command the guide test neither runs nor mirrors: mark its block no-run,"
                    + " or teach the test to run it");
        }
    }

    /** The variable a shell line sets, its name and its value as groups 1 and 2, if the line sets one. */
    private static Optional<Matcher> setsVariable(String line) {
        return SETS_VARIABLE.stream()
                .map(pattern -> pattern.matcher(line))
                .filter(Matcher::matches)
                .findFirst();
    }

    /**
     * Refuses a PowerShell block that follows no shell block, and a twin whose commands are not its shell block's: the
     * same words, command for command, where a line that sets a variable sets the same one to the same value. The
     * shell block runs in the twin's place, so a reader in PowerShell runs what the guide test ran.
     */
    private static void theTwinsMirrorTheirShellBlocks(Page page) {
        List<Block> blocks = page.blocks();
        for (int index = 0; index < blocks.size(); index++) {
            Block twin = blocks.get(index);
            if (!twin.twin() || !twin.shell()) {
                continue;
            }
            Block shell = index > 0 ? blocks.get(index - 1) : null;
            if (shell == null || !shell.shell() || shell.twin()) {
                fail(page.name() + ":" + twin.line() + ": a PowerShell block follows no shell block, whose twin it"
                        + " would be: mark a block that stands alone no-run");
            }
            List<String> shown = mirrored(shell);
            List<String> twins = mirrored(twin);
            if (!shown.equals(twins)) {
                fail(page.name() + ":" + twin.line() + ": a PowerShell block after a shell block is its twin and"
                        + " shows its commands, but this one differs from the shell block on line " + shell.line()
                        + ": " + twins + ", where the shell block shows " + shown);
            }
        }
    }

    /** A shell block's commands as its twin must show them: a variable it sets by name and value, any other by words. */
    private static List<String> mirrored(Block block) {
        return commands(block.code(), block.language()).stream()
                .filter(command -> !command.isEmpty() && !command.startsWith("#"))
                .map(command -> setsVariable(command)
                        .map(variable -> "sets " + variable.group(1) + " to " + unquoted(variable.group(2)))
                        .orElseGet(() -> String.join(" ", command.split("\\s+"))))
                .toList();
    }

    /** A value a shell line gives a variable, without the quotes around it. */
    private static String unquoted(String value) {
        String stripped = value.strip();
        boolean quoted = stripped.length() >= 2
                && (stripped.charAt(0) == '"' || stripped.charAt(0) == '\'')
                && stripped.charAt(stripped.length() - 1) == stripped.charAt(0);
        return quoted ? stripped.substring(1, stripped.length() - 1) : stripped;
    }

    /**
     * What a reader's value of a variable is on the TLS test server: the quickstart's user and password stand for the
     * server's, and every other value is itself.
     */
    private static String onTestServer(String value) throws IOException {
        String text = Files.readString(manual().resolve("quickstart.md")).replace("\r\n", "\n");
        ConnectionUrl quickstart = blocks("quickstart.md", text, false).stream()
                .filter(block -> SHELLS.contains(block.language()))
                .map(block -> SERVER_URL.matcher(block.code()))
                .filter(Matcher::find)
                .map(server -> ConnectionUrl.parse(server.group()))
                .findFirst()
                .orElseThrow(() -> new AssertionFailedError("quickstart.md: no shell block names the server's URL"));
        ConnectionUrl tls = ConnectionUrl.parse(Servers.tls());
        if (value.equals(quickstart.password())) {
            return tls.password();
        }
        return value.equals(quickstart.user()) ? tls.user() : value;
    }

    /**
     * Whether a program opens a connection or a pool from a URL written into it: in the call, or through a variable the
     * URL is assigned to. A URL the program only parses or prints connects nothing.
     */
    private static boolean connectsLiterally(String code) {
        if (CONNECTS_LITERALLY.matcher(code).find()) {
            return true;
        }
        Matcher assigned = URL_VARIABLE.matcher(code);
        while (assigned.find()) {
            Pattern passed = Pattern.compile("\\b(?:connect|pool)\\(\\s*" + Pattern.quote(assigned.group(1)) + "\\b");
            if (passed.matcher(code).find()) {
                return true;
            }
        }
        return false;
    }

    /**
     * The README's first block under {@code ## Install} is the line that adds the client to a build, which the
     * project's {@code build.gradle.kts} holds as written, so the project the guide test builds is the one the install
     * block names.
     */
    private static void theInstallBlockIsTheProjects(Page readme) {
        Block install = readme.blocks().stream()
                .filter(block -> block.section().equals("Install"))
                .findFirst()
                .orElseThrow(() -> new AssertionFailedError("README.md: the guide has no \"## Install\" section"));
        Matcher coordinate = CLIENT_COORDINATE.matcher(install.code());
        if (!install.buildLines() || !coordinate.find()) {
            fail("README.md:" + install.line() + ": the first block under \"## Install\" is not the Gradle line that"
                    + " adds io.mnemic:mnemic-client to a build");
        }
        String line = install.code()
                .lines()
                .filter(each -> each.contains(coordinate.group()))
                .findFirst()
                .orElseThrow()
                .strip();
        Block build = readme.blocks().stream()
                .filter(block -> block.title().equals("build.gradle.kts"))
                .findFirst()
                .orElseThrow(() -> new AssertionFailedError("README.md: the README has no block titled"
                        + " build.gradle.kts, the project its programs run in"));
        if (build.code().lines().map(String::strip).noneMatch(line::equals)) {
            fail("README.md:" + build.line() + ": build.gradle.kts does not hold the install block's line " + line);
        }
    }

    /**
     * The guide's collections are the sample database's: the setup script of {@code MqlReference/sample-database.md},
     * run in a database of its own, gives every collection the same {@code DESCRIBE COLLECTION} row, but for the
     * columns the data decides.
     */
    private static void theCatalogIsTheSampleDatabases(Path manual, String database, String sample) throws IOException {
        Path page = manual.resolve("MqlReference/sample-database.md");
        Block script = blocks("sample-database.md", Files.readString(page).replace("\r\n", "\n"), false).stream()
                .filter(block -> block.section().equals("The setup script")
                        && block.language().equals("sql"))
                .findFirst()
                .orElseThrow(() ->
                        new AssertionFailedError("sample-database.md: no sql block under \"## The setup script\""));
        try (Connection connection = Mnemic.connect(mnemicUrl(sample))) {
            for (String statement : statements(script.code())) {
                connection.execute(statement);
            }
        }
        assertEquals(
                describe(sample),
                describe(database),
                "README.md: the collections the README creates are not those of sample-database.md's setup script");
    }

    /** The statements of a script, each without the {@code ;} that ends it, cut where a {@code ;} stands in code. */
    private static List<String> statements(String script) {
        List<String> statements = new ArrayList<>();
        int start = 0;
        for (int at = script.indexOf(';'); at >= 0; at = script.indexOf(';', at + 1)) {
            if (MqlText.scanner().at(script, at).state() == MqlText.State.CODE) {
                statements.add(MqlText.strip(script.substring(start, at)));
                start = at + 1;
            }
        }
        String rest = MqlText.strip(script.substring(start));
        if (!rest.isEmpty()) {
            statements.add(rest);
        }
        return statements;
    }

    /** Each collection of a database outside {@code [Mnemic]}, by name, as {@code DESCRIBE COLLECTION} describes it. */
    private static Map<String, Map<String, Object>> describe(String database) {
        Map<String, Map<String, Object>> described = new LinkedHashMap<>();
        try (Connection connection = Mnemic.connect(mnemicUrl(database))) {
            for (Row collection : connection
                    .execute("FROM [Mnemic].[Collections] ORDER BY [Name] SELECT [Name]")
                    .rows()) {
                String name = (String) Objects.requireNonNull(collection.get("Name"));
                List<String> parts = MqlNames.parse(name);
                if (MqlNames.same(parts.getFirst(), "Mnemic")) {
                    continue;
                }
                Row row = connection
                        .execute(Statement.builder()
                                .text("DESCRIBE COLLECTION ")
                                .name(parts.toArray(String[]::new))
                                .build())
                        .rows()
                        .getFirst();
                Map<String, Object> schema = new LinkedHashMap<>(row.toMap());
                schema.keySet().removeAll(NOT_SCHEMA);
                described.put(name, schema);
            }
        }
        return described;
    }

    /**
     * What a program after the README leaves as it found it, as lines of text: each collection as
     * {@code DESCRIBE COLLECTION} describes it ({@link #describe}), its rows without their {@code Meta}, which every
     * write that puts a row back changes, and the enums. A temporal collection's rows are its versions valid now or
     * later, each with its {@code Meta}'s {@code ValidFrom} and {@code ValidTo}: its past is history no program can take
     * back, while a version scheduled for later is one it can cancel, and a program that cuts or extends a current
     * version's validity changes them.
     */
    private static List<String> state(String database) {
        List<String> lines = new ArrayList<>();
        Map<String, Map<String, Object>> described = describe(database);
        try (Connection connection = Mnemic.connect(mnemicUrl(database))) {
            for (Map.Entry<String, Map<String, Object>> collection : described.entrySet()) {
                lines.add(collection.getKey() + " " + render(collection.getValue()));
                String read = "FROM " + collection.getKey();
                if (Boolean.TRUE.equals(collection.getValue().get("IsTemporal"))) {
                    read += " IN BETWEEN NOW AND '9999-12-31T23:59:59.9999999Z'"
                            + " SELECT *, [Meta].[ValidFrom] AS [VersionValidFrom], [Meta].[ValidTo] AS [VersionValidTo]";
                }
                List<String> rows = new ArrayList<>();
                for (Row row : connection.execute(read).rows()) {
                    Map<String, Object> values = new LinkedHashMap<>(row.toMap());
                    values.remove("Meta");
                    rows.add(collection.getKey() + " row " + render(values));
                }
                rows.sort(null);
                lines.addAll(rows);
            }
            for (Row row :
                    connection.execute("FROM [Mnemic].[Enums] ORDER BY [Name]").rows()) {
                Map<String, Object> values = new LinkedHashMap<>(row.toMap());
                values.remove("Id");
                lines.add("enum " + render(values));
            }
        }
        return lines;
    }

    /** A value as text that is the same for the same value: bytes in hex, arrays by their elements. */
    private static String render(Object value) {
        if (value instanceof byte[] bytes) {
            return HexFormat.of().formatHex(bytes);
        }
        if (value instanceof float[] floats) {
            return Arrays.toString(floats);
        }
        if (value instanceof List<?> list) {
            return list.stream().map(GuideTest::render).toList().toString();
        }
        if (value instanceof Map<?, ?> map) {
            List<String> entries = new ArrayList<>();
            map.forEach((key, item) -> entries.add(key + "=" + render(item)));
            return "{" + String.join(", ", entries) + "}";
        }
        return String.valueOf(value);
    }

    /**
     * The lines two states hold a different number of times: {@code - } and a line the README's state holds more
     * often, {@code + } and one the state after the program holds more often.
     */
    private static String difference(List<String> made, List<String> now) {
        Map<String, Integer> counts = new java.util.TreeMap<>();
        made.forEach(line -> counts.merge(line, 1, Integer::sum));
        now.forEach(line -> counts.merge(line, -1, Integer::sum));
        StringBuilder text = new StringBuilder();
        counts.forEach((line, count) -> {
            for (int each = 0; each < Math.abs(count); each++) {
                text.append(count > 0 ? "- " : "+ ").append(line).append('\n');
            }
        });
        return text.toString();
    }

    /**
     * After a program of a page after the README, the database is what the README made, so a program that changes it
     * puts back what it changed (STYLE.md rule 18). A program that begins a migration leaves the state the programs
     * after it find.
     */
    private static void checkRestored(Page page, String database, int line, String code) {
        List<String> made = MADE.get(database);
        if (made == null || page.readme()) {
            return;
        }
        List<String> now = state(database);
        if (code.contains("BEGIN MIGRATION")) {
            MADE.put(database, now);
        } else if (!now.equals(made)) {
            fail(page.name() + ":" + line + ": the program leaves the sample database other than the README made it,"
                    + " and a program puts back what it changed (STYLE.md rule 18):\n" + difference(made, now));
        }
    }

    /**
     * The guide's pages in the order they run: the README, then the pages its {@code ## Pages} list links. A page the
     * list links that the folder lacks fails, and so does a page of the folder the list does not link.
     */
    private static List<String> pages(Path folder) {
        Path readme = folder.resolve("README.md");
        if (!Files.isRegularFile(readme)) {
            fail("The guide's pages are missing from " + folder
                    + ": check out the manual, or set MNEMIC_GUIDE_DIR to its Clients/Java folder.");
        }
        List<String> lines;
        List<String> found;
        try {
            lines = List.of(Files.readString(readme).replace("\r\n", "\n").split("\n", -1));
            try (Stream<Path> listed = Files.list(folder)) {
                found = listed.map(page -> page.getFileName().toString())
                        .filter(page -> page.endsWith(".md"))
                        .sorted()
                        .toList();
            }
        } catch (IOException failure) {
            throw new AssertionFailedError("The guide's pages in " + folder + " cannot be read", failure);
        }
        int start = lines.indexOf("## Pages");
        if (start < 0) {
            fail("README.md: the guide has no \"## Pages\" list, which names the pages the guide test runs");
        }
        List<String> pages = new ArrayList<>(List.of("README.md"));
        for (int index = start + 1; index < lines.size() && !lines.get(index).startsWith("#"); index++) {
            Matcher listed = LISTED.matcher(lines.get(index));
            if (!listed.find()) {
                continue;
            }
            String page = listed.group(1);
            if (pages.contains(page)) {
                fail("README.md:" + (index + 1) + ": the \"## Pages\" list links " + page + " twice");
            }
            if (!Files.isRegularFile(folder.resolve(page))) {
                fail("README.md:" + (index + 1) + ": the \"## Pages\" list links " + page + ", which is missing from "
                        + folder);
            }
            pages.add(page);
        }
        for (String page : found) {
            if (!pages.contains(page)) {
                fail(page + ":1: README.md's \"## Pages\" list does not link this page, so the guide test would not "
                        + "run it");
            }
        }
        return pages;
    }

    /**
     * A page's fenced blocks in order. On a page of the guide a first word the test cannot classify fails, and so does an
     * info string that holds {@code title=} but not as {@code title="<file>"}, a title the test would not read; another
     * page of the manual, which the test only reads, holds blocks of any language.
     */
    private static List<Block> blocks(String page, String text, boolean guide) {
        List<Block> blocks = new ArrayList<>();
        Matcher fence = FENCE.matcher(text);
        while (fence.find()) {
            String language = fence.group(1);
            String info = fence.group(2);
            String before = text.substring(0, fence.start());
            int line = 1 + (int) before.chars().filter(c -> c == '\n').count();
            if (guide
                    && !language.equals("java")
                    && !language.equals("kotlin")
                    && !SHELLS.contains(language)
                    && !SHOWN.contains(language)) {
                fail(page + ":" + line + ": the fence's first word, '" + language
                        + "', names no language the guide test reads");
            }
            Matcher title = TITLE.matcher(info);
            String named = "";
            if (title.find()) {
                named = title.group(1);
            } else if (info.contains("title=")) {
                fail(page + ":" + line + ": the fence's title is not written title=\"<file>\": " + info);
            }
            String trimmed = before.stripTrailing();
            boolean output = language.equals("text")
                    && trimmed.substring(trimmed.lastIndexOf('\n') + 1).endsWith("It prints:");
            boolean noRun = List.of(info.strip().split("\\s+")).contains("no-run");
            blocks.add(new Block(language, named, fence.group(3), line, section(before), output, noRun));
        }
        return blocks;
    }

    /**
     * A shell block's commands, each line that ends in its shell's continuation joined with the line after it, as the
     * shell joins them: a backslash in bash, a backtick in PowerShell.
     */
    private static List<String> commands(String code, String language) {
        String continuation = TWINS.contains(language) ? "`" : "\\";
        List<String> commands = new ArrayList<>();
        StringBuilder command = new StringBuilder();
        for (String line : code.split("\n", -1)) {
            if (line.endsWith(continuation)) {
                command.append(line, 0, line.length() - 1).append(' ');
                continue;
            }
            commands.add(command.append(line).toString().strip());
            command.setLength(0);
        }
        return commands;
    }

    /** The heading of the {@code ##} section that text before a block ends in, empty above the first. */
    private static String section(String before) {
        String section = "";
        boolean fenced = false;
        for (String line : before.split("\n", -1)) {
            if (line.startsWith("```")) {
                fenced = !fenced;
            } else if (!fenced && line.startsWith("## ")) {
                section = line.substring(3).strip();
            }
        }
        return section;
    }

    /**
     * An output's lines: cut at each line feed, a carriage return before a line feed dropped and one inside a line
     * kept, the spaces and tabs that end a line dropped and no other white space, and the empty lines that end it
     * removed (STYLE.md, "What an output matches").
     */
    private static List<String> outputLines(String text) {
        List<String> lines =
                new ArrayList<>(Stream.of(text.replace("\r\n", "\n").split("\n", -1))
                        .map(GuideTest::withoutTrailingBlanks)
                        .toList());
        while (!lines.isEmpty() && lines.getLast().isEmpty()) {
            lines.removeLast();
        }
        return lines;
    }

    private static String withoutTrailingBlanks(String line) {
        int end = line.length();
        while (end > 0 && (line.charAt(end - 1) == ' ' || line.charAt(end - 1) == '\t')) {
            end--;
        }
        return line.substring(0, end);
    }

    /**
     * Whether a program printed what an output block shows: line for line, {@code <uuid>}, {@code <instant>},
     * {@code <n>}, {@code <hex>} and {@code <fingerprint>} standing for such a value inside a line and a line of
     * {@code ...} for any number of lines.
     */
    private static boolean printedAs(String shown, String printed) {
        List<String> want = outputLines(shown);
        List<String> got = outputLines(printed);
        List<Pattern> patterns = new ArrayList<>();
        for (String line : want) {
            StringBuilder pattern = new StringBuilder();
            Matcher placeholder = PLACEHOLDER.matcher(line);
            int at = 0;
            while (placeholder.find()) {
                pattern.append(Pattern.quote(line.substring(at, placeholder.start())))
                        .append(PLACEHOLDERS.get(placeholder.group()));
                at = placeholder.end();
            }
            pattern.append(Pattern.quote(line.substring(at)));
            patterns.add(line.equals("...") ? null : Pattern.compile(pattern.toString()));
        }
        return matches(patterns, got, 0, 0, new HashMap<>());
    }

    private static boolean matches(List<Pattern> want, List<String> got, int w, int g, Map<Long, Boolean> tried) {
        long key = ((long) w << 32) | g;
        Boolean known = tried.get(key);
        if (known != null) {
            return known;
        }
        boolean result;
        Pattern pattern = w < want.size() ? want.get(w) : null;
        if (w == want.size()) {
            result = g == got.size();
        } else if (pattern == null) {
            result = false;
            for (int next = g; next <= got.size() && !result; next++) {
                result = matches(want, got, w + 1, next, tried);
            }
        } else {
            result = g < got.size() && pattern.matcher(got.get(g)).matches() && matches(want, got, w + 1, g + 1, tried);
        }
        tried.put(key, result);
        return result;
    }

    /** The TLS test server's certificate fingerprint, 64 hexadecimal digits. */
    private static String fingerprint() {
        return Servers.fingerprint().replace(":", "");
    }

    /**
     * The {@code MNEMIC_URL} a program gets: its database on the TLS server, with that server's fingerprint, as the
     * quickstart's carries its server's.
     */
    private static String mnemicUrl(String database) {
        return Servers.withDatabase(Servers.tls(), database) + "?fingerprint=" + fingerprint();
    }

    /**
     * Runs one page's examples in order, in a Gradle project of their own on the guide's database: the page's own, or
     * else the README's with the build lines the page adds. The project's folder holds only the files the page's
     * blocks write, and its programs and commands get only the variables a reader's terminal holds.
     */
    private static void run(Page page, Page readme, String database) throws Exception {
        String name = page.name().replace(".md", "").toLowerCase(Locale.ROOT);
        Path work = Files.createTempDirectory("mnemic-guide-" + name);
        // The variables the page's shell blocks set, as the TLS test server needs them.
        Map<String, String> set = new LinkedHashMap<>();
        try {
            // The classes the generator's files compile into, which every example of the page runs with.
            Files.createDirectories(work.resolve("classes"));
            if (!page.project()) {
                for (Block block : readme.blocks()) {
                    if (block.projectFile()) {
                        writeProjectFile(work, block, readme);
                    }
                }
            }
            int index = 0;
            int ran = 0;
            Path generated = null;
            // What the project's class paths are while its build stays as it is, resolved when a program needs them.
            ClassPath classPath = null;
            // What the page's last program or command printed, which an output block shows, and the line it ran on.
            String printed = "";
            int last = 0;
            Block program = null;
            for (Block block : page.blocks()) {
                index++;
                String language = block.language();
                String code = block.code();
                String where = page.name() + ":" + block.line();
                if (block.projectFile()) {
                    writeProjectFile(work, block, page);
                } else if (block.buildLines()) {
                    if (!page.project()) {
                        Files.writeString(
                                work.resolve("build.gradle.kts"), "\n" + ownVersions(code), StandardOpenOption.APPEND);
                        classPath = null;
                    }
                } else if (block.output()) {
                    if (last == 0) {
                        fail(where + ": an output block before any program on the page");
                    }
                    if (!printedAs(code, printed)) {
                        fail(where + ": the output block is not what the block on line " + last + " printed:\n"
                                + "--- the block\n" + code + "--- printed\n" + printed);
                    }
                } else if (block.shell() && !block.twin()) {
                    for (String line : commands(code, language)) {
                        Matcher command = CODEGEN.matcher(line);
                        Matcher gradle = GRADLE.matcher(line);
                        Optional<Matcher> variable = setsVariable(line);
                        Map<String, String> terminal = terminal(database, set);
                        if (variable.isPresent()) {
                            set.put(
                                    variable.get().group(1),
                                    onTestServer(unquoted(variable.get().group(2))));
                        } else if (line.startsWith(KEYTOOL)) {
                            List<String> arguments = words(line.substring(KEYTOOL.length()));
                            printed = at(where, () -> keytool(work, arguments, terminal));
                            last = block.line();
                            ran++;
                        } else if (command.matches()) {
                            if (classPath == null) {
                                classPath = classPath(work, where);
                            }
                            ClassPath compiled = classPath;
                            List<String> arguments = words(Objects.requireNonNullElse(command.group(2), ""));
                            printed = at(where, () -> generate(work, arguments, terminal, compiled));
                            int out = arguments.indexOf("--out");
                            if (out >= 0) {
                                generated = work.resolve(arguments.get(out + 1));
                            }
                            last = block.line();
                            ran++;
                        } else if (gradle.matches() && page.project()) {
                            if (line.equals(RUN) && program == null) {
                                fail(where + ": " + RUN + " before any program of the project");
                            }
                            String task = gradle.group(1);
                            Block ranProgram = program;
                            printed = at(where, () -> {
                                String out = gradle(work, task, terminal);
                                if (task.equals("run")
                                        && PRINTS.matcher(Objects.requireNonNull(ranProgram)
                                                        .code())
                                                .find()
                                        && out.isBlank()) {
                                    fail("the program printed nothing:\n" + ranProgram.code());
                                }
                                return out;
                            });
                            last = block.line();
                            ran++;
                            if (task.equals("run") && ranProgram != null) {
                                checkRestored(page, database, ranProgram.line(), ranProgram.code());
                            }
                        } else if (gradle.matches() && !line.equals(RUN)) {
                            // A task of the README's project, such as one that runs the generator, which may write
                            // the sources the programs after it compile against.
                            if (classPath == null) {
                                classPath = classPath(work, where);
                            }
                            ClassPath compiled = classPath;
                            String task = gradle.group(1);
                            printed = at(where, () -> {
                                String out = gradle(work, task, terminal);
                                compileGenerated(work, compiled);
                                return out;
                            });
                            last = block.line();
                            ran++;
                        }
                    }
                } else if (language.equals("java") && code.startsWith("// Generated by mnemic-codegen")) {
                    if (generated == null) {
                        fail(where + ": a generated file before any mnemic-codegen command");
                    }
                    String written = Files.readString(generated);
                    String header = written.substring(0, written.indexOf('\n'));
                    assertTrue(GENERATED.matcher(header).matches(), header);
                    assertEquals(
                            code.substring(code.indexOf('\n')),
                            written.substring(written.indexOf('\n')),
                            where + ": the block is not the file mnemic-codegen wrote");
                    ran++;
                } else if (block.program()) {
                    program = block;
                    if (page.project()) {
                        writeProjectFile(work, block, page);
                        continue;
                    }
                    if (classPath == null) {
                        classPath = classPath(work, where);
                    }
                    ClassPath compiled = classPath;
                    Map<String, String> variables = terminal(database, set);
                    int number = index;
                    String output = at(where, () -> runJava(work, number, code, variables, compiled));
                    if (PRINTS.matcher(code).find() && output.isBlank()) {
                        fail(where + ": the example printed nothing:\n" + code);
                    }
                    printed = output;
                    last = block.line();
                    ran++;
                    checkRestored(page, database, block.line(), code);
                }
            }
            if (ran == 0) {
                fail(page.name() + " has no examples that ran");
            }
        } finally {
            delete(work);
        }
    }

    /** What a block's run gave, or its failure, named by the page and line of the block. */
    private static String at(String where, Callable<String> block) throws Exception {
        try {
            return block.call();
        } catch (AssertionFailedError failure) {
            throw new AssertionFailedError(where + ": " + failure.getMessage(), failure);
        }
    }

    /**
     * Drops the databases the examples made on the TLS server, if they made them, over a server-level connection that
     * the server's fingerprint trusts, as the programs' {@code MNEMIC_URL} does.
     */
    private static void dropSecure(List<String> names) {
        try (Connection connection = Mnemic.connect(Servers.tls() + "?fingerprint=" + fingerprint())) {
            for (String name : names) {
                try {
                    connection.execute(Statement.builder()
                            .text("DROP DATABASE ")
                            .name(name)
                            .build());
                } catch (ServerException missing) {
                    // No example made it.
                }
            }
        }
    }

    /**
     * Writes a titled block into the working folder, at the path its title names. A {@code build.gradle.kts}
     * resolves this build's artifacts from this build's Maven repository, at this build's version, before Maven
     * Central, which serves everything else.
     */
    private static void writeProjectFile(Path work, Block block, Page page) throws IOException {
        Path target = work.resolve(block.title()).normalize();
        String where = page.name() + ":" + block.line();
        if (!target.startsWith(work)) {
            fail(where + ": the title " + block.title() + " names a file outside the project");
        }
        String code = block.code();
        if (block.title().equals("build.gradle.kts")) {
            if (!code.contains("mavenCentral()")) {
                fail(where + ": build.gradle.kts resolves its dependencies from no mavenCentral()");
            }
            String repository =
                    Path.of(property("mnemic.guide.repository")).toUri().toString();
            code = ownVersions(code)
                    .replace(
                            "mavenCentral()",
                            "maven {\n        url = uri(\"" + repository + "\")\n    }\n    mavenCentral()");
        }
        Files.createDirectories(Objects.requireNonNull(target.getParent()));
        Files.writeString(target, code);
    }

    /** A build's lines with each artifact of this build at this build's version, which its Maven repository holds. */
    private static String ownVersions(String code) {
        return OWN_COORDINATE
                .matcher(code)
                .replaceAll(matched -> Matcher.quoteReplacement(
                        "io.mnemic:" + matched.group(1) + ":" + property("mnemic.guide.version")));
    }

    /** The words of a command line, with '…' and "…" quoting. */
    private static List<String> words(String line) {
        List<String> words = new ArrayList<>();
        StringBuilder word = new StringBuilder();
        char quote = 0;
        boolean inWord = false;
        for (int index = 0; index < line.length(); index++) {
            char each = line.charAt(index);
            if (quote != 0 && each == quote) {
                quote = 0;
            } else if (quote != 0) {
                word.append(each);
            } else if (each == '\'' || each == '"') {
                quote = each;
                inWord = true;
            } else if (each == ' ' || each == '\t') {
                if (inWord) {
                    words.add(word.toString());
                    word.setLength(0);
                    inWord = false;
                }
            } else {
                word.append(each);
                inWord = true;
            }
        }
        if (inWord) {
            words.add(word.toString());
        }
        return words;
    }

    private static String java() {
        return ProcessHandle.current().info().command().orElseThrow();
    }

    /**
     * Runs the generator with the program's variables and compiles the files it wrote; what it printed on standard
     * output.
     */
    private static String generate(
            Path work, List<String> arguments, Map<String, String> variables, ClassPath classPath) throws Exception {
        List<String> command = new ArrayList<>(List.of(java(), "-jar", property("mnemic.guide.codegen")));
        command.addAll(arguments);
        Streams written = execute(work, command, variables);
        String output = written.out() + written.err();
        compileGenerated(work, classPath);
        assertTrue(output.isEmpty() || !output.contains("Exception"), output);
        return written.out();
    }

    /**
     * Compiles the generated sources of the project's {@code src} folder into the classes every later program of the
     * page runs with.
     */
    private static void compileGenerated(Path work, ClassPath classPath) throws IOException {
        Path src = work.resolve("src");
        if (!Files.isDirectory(src)) {
            return;
        }
        List<String> sources;
        try (Stream<Path> walked = Files.walk(src)) {
            sources = walked.filter(path -> path.toString().endsWith(".java"))
                    .map(Path::toString)
                    .toList();
        }
        if (sources.isEmpty()) {
            return;
        }
        compile(classPath.compile() + File.pathSeparator + work.resolve("classes"), work.resolve("classes"), sources);
    }

    /**
     * Runs a task of the page's project as its Gradle command does, with this build's Gradle in a daemon of the run's
     * own, on the test's JDK, under the init script that holds the compilers to warnings as errors, and fails on a
     * build script's warning or a Gradle deprecation; what the build printed on standard output. The project takes only
     * files whose SHA-256 this repository's verification metadata holds, plugins and transitive ones included, but for the
     * client's own, which this build made a moment ago.
     */
    private static String gradle(Path work, String task, Map<String, String> variables) throws Exception {
        Map<String, String> environment = new HashMap<>(variables);
        environment.put("JAVA_HOME", System.getProperty("java.home"));
        Path init = Path.of(Objects.requireNonNull(GuideTest.class.getResource("/guide.init.gradle"))
                .toURI());
        String metadata = Files.readString(Path.of(property("mnemic.guide.verification")));
        String trusting = metadata.replace(
                "   </configuration>",
                "      <trusted-artifacts>\n         <trust group=\"io.mnemic\"/>\n      </trusted-artifacts>\n   </configuration>");
        if (trusting.equals(metadata)) {
            fail("The verification metadata has no <configuration> to trust the client's own artifacts in.");
        }
        Files.createDirectories(work.resolve("gradle"));
        Files.writeString(work.resolve("gradle").resolve("verification-metadata.xml"), trusting);
        return execute(
                        work,
                        List.of(
                                property("mnemic.guide.gradle"),
                                "--no-daemon",
                                "--quiet",
                                "--warning-mode",
                                "fail",
                                "--init-script",
                                init.toString(),
                                "-Porg.gradle.kotlin.dsl.allWarningsAsErrors=true",
                                "-Pkotlin.compiler.execution.strategy=in-process",
                                task),
                        environment)
                .out();
    }

    /**
     * The class paths of the project in the working folder, as its build files resolve them, asked of Gradle once for
     * each text of those files.
     */
    private static ClassPath classPath(Path work, String where) throws Exception {
        String key = Files.readString(work.resolve("settings.gradle.kts")) + "\n"
                + Files.readString(work.resolve("build.gradle.kts"));
        ClassPath known = RESOLVED.get(key);
        if (known != null) {
            return known;
        }
        String printed;
        try {
            printed = gradle(work, "mnemicGuideClasspath", Map.of());
        } catch (AssertionFailedError failure) {
            throw new AssertionFailedError(
                    where + ": the project does not build with the build lines its page adds:\n" + failure.getMessage(),
                    failure);
        }
        String compile = null;
        String runtime = null;
        for (String line : printed.lines().toList()) {
            if (line.startsWith("mnemic.compile=")) {
                compile = line.substring("mnemic.compile=".length());
            } else if (line.startsWith("mnemic.runtime=")) {
                runtime = line.substring("mnemic.runtime=".length());
            }
        }
        if (compile == null || runtime == null) {
            fail(where + ": the project's class paths are missing from what Gradle printed:\n" + printed);
        }
        ClassPath resolved = new ClassPath(compile, runtime);
        RESOLVED.put(key, resolved);
        return resolved;
    }

    private static void compile(String classPath, Path classes, List<String> sources) throws IOException {
        JavaCompiler compiler = ToolProvider.getSystemJavaCompiler();
        Files.createDirectories(classes);
        List<String> arguments = new ArrayList<>(List.of(
                "-classpath", classPath, "-d", classes.toString(), "-encoding", "UTF-8", "-Xlint:all", "-Werror"));
        arguments.addAll(sources);
        ByteArrayOutputStream errors = new ByteArrayOutputStream();
        PrintStream stream = new PrintStream(errors, true, StandardCharsets.UTF_8);
        int result = compiler.run(null, stream, stream, arguments.toArray(String[]::new));
        if (result != 0) {
            fail("the program does not compile in the README's project with the build lines its page adds:\n"
                    + errors.toString(StandardCharsets.UTF_8) + "\n"
                    + String.join("\n", sources.stream().map(GuideTest::read).toList()));
        }
    }

    private static String read(String path) {
        try {
            return path + ":\n" + Files.readString(Path.of(path));
        } catch (IOException failure) {
            return path + ": " + failure;
        }
    }

    /**
     * Compiles a page's program against its project's compile class path into a folder of its own, so two programs of
     * one class name never meet, and runs it on the project's runtime class path, as {@code gradle --quiet run} does.
     */
    private static String runJava(Path work, int index, String code, Map<String, String> variables, ClassPath classPath)
            throws Exception {
        Matcher declared = CLASS.matcher(code);
        if (!declared.find()) {
            fail("example " + index + " declares no public class:\n" + code);
        }
        Matcher packaged = PACKAGE.matcher(code);
        String main = packaged.find() ? packaged.group(1) + "." + declared.group(1) : declared.group(1);
        Path folder = work.resolve("examples").resolve("e" + index);
        Files.createDirectories(folder);
        Path source = folder.resolve(declared.group(1) + ".java");
        Files.writeString(source, code);
        Path classes = work.resolve("examples").resolve("c" + index);
        Path generated = work.resolve("classes");
        compile(classPath.compile() + File.pathSeparator + generated, classes, List.of(source.toString()));
        String runtime = classPath.runtime() + File.pathSeparator + generated + File.pathSeparator + classes;
        return execute(work, List.of(java(), "-cp", runtime, main), variables).out();
    }

    /**
     * The variables of a reader's terminal, which a program or a command of a page gets: {@code MNEMIC_URL}, which the
     * quickstart sets, and the variables the page's shell blocks set before it.
     */
    private static Map<String, String> terminal(String database, Map<String, String> set) {
        Map<String, String> variables = new LinkedHashMap<>(set);
        variables.put(MNEMIC_URL, mnemicUrl(database));
        return Map.copyOf(variables);
    }

    /** What a command wrote: its standard output, which an output block shows, and its standard error. */
    private record Streams(String out, String err) {}

    /**
     * Runs a command in the working folder within the limit, with the test's environment but its {@code MNEMIC_URL}
     * and {@code MNEMIC_TLS_FINGERPRINT}, and the variables given; what it wrote, or a failure with both of its streams.
     */
    private static Streams execute(Path work, List<String> command, Map<String, String> variables) throws Exception {
        ProcessBuilder builder = new ProcessBuilder(command).directory(work.toFile());
        for (String inherited : List.of(MNEMIC_URL, "MNEMIC_TLS_FINGERPRINT")) {
            builder.environment().remove(inherited);
        }
        builder.environment().putAll(variables);
        Path out = Files.createTempFile(work, "output", ".txt");
        Path err = Files.createTempFile(work, "errors", ".txt");
        builder.redirectOutput(out.toFile());
        builder.redirectError(err.toFile());
        Process process = builder.start();
        if (!process.waitFor(LIMIT_MINUTES, TimeUnit.MINUTES)) {
            process.descendants().forEach(ProcessHandle::destroyForcibly);
            process.destroyForcibly();
            fail(String.join(" ", command) + " ran longer than " + LIMIT_MINUTES + " minutes:\n" + Files.readString(out)
                    + Files.readString(err));
        }
        Streams written = new Streams(Files.readString(out), Files.readString(err));
        Files.delete(out);
        Files.delete(err);
        if (process.exitValue() != 0) {
            fail(String.join(" ", command) + " exited with " + process.exitValue() + ":\n" + written.out()
                    + written.err());
        }
        return written;
    }

    /**
     * Runs a page's {@code keytool} command with its arguments, by the keytool of the test's JDK, which every JDK holds
     * beside its {@code java}; what it printed on standard output.
     */
    private static String keytool(Path work, List<String> arguments, Map<String, String> variables) throws Exception {
        Path keytool = Path.of(java()).resolveSibling(File.separatorChar == '\\' ? "keytool.exe" : "keytool");
        List<String> command = new ArrayList<>(List.of(keytool.toString()));
        command.addAll(arguments);
        return execute(work, command, variables).out();
    }

    private static void delete(Path folder) throws IOException {
        if (!Files.exists(folder)) {
            return;
        }
        try (Stream<Path> walked = Files.walk(folder)) {
            for (Path each : walked.sorted(java.util.Comparator.reverseOrder()).toList()) {
                Files.deleteIfExists(each);
            }
        }
    }
}
