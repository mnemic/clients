// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.io.UncheckedIOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.regex.Pattern;
import java.util.stream.Stream;
import org.junit.jupiter.api.Test;

/**
 * {@link MqlText} is the one scanner of MQL text in the build: the operation name, the subscribe check, the statement
 * builder, the code generator's names and the scripted engine read MQL through it, so a comment, a string or a name
 * is read one way everywhere. A second scanner shows itself by testing for a comment's delimiters, a {@code -} and
 * another {@code -} or a {@code /} and a {@code *} compared character by character, or a delimiter searched for as a
 * string; this test finds either in every module's production sources and the test fixtures, outside {@code MqlText}.
 */
class MqlTextOwnerTest {
    private static final List<String> TREES = List.of(
            "client/src/main",
            "client/src/testFixtures",
            "client-kotlin/src/main",
            "client-opentelemetry/src/main",
            "codegen/src/main");

    private static final Path OWNER = Path.of("client/src/main/java/io/mnemic/client/internal/protocol/MqlText.java");

    private static final Pattern DASHES = Pattern.compile("'-'.*'-'");
    private static final Pattern SLASH_STAR = Pattern.compile("'/'.*'\\*'|'\\*'.*'/'");
    private static final Pattern SEARCHED =
            Pattern.compile("\\.(startsWith|endsWith|indexOf|lastIndexOf|contains|split|regionMatches|replace)"
                    + "\\(\"(--|/\\*|\\*/)\"");

    /** The searches for a delimiter that read no MQL, each with what it reads instead. */
    private static final Map<String, String> NOT_MQL = Map.of(
            "codegen/src/main/java/io/mnemic/codegen/Main.java",
            "arg.startsWith(\"--\"): a command-line option",
            "codegen/src/main/java/io/mnemic/codegen/Names.java",
            "safe.contains(\"*/\"): the end of a Java comment in a generated doc comment");

    @Test
    void noSourceButMqlTextScansForAComment() {
        Path root = Path.of(System.getProperty("mnemic.sources"));
        List<String> found = new ArrayList<>();
        int files = 0;
        for (String tree : TREES) {
            for (Path file : sources(root.resolve(tree))) {
                files++;
                Path relative = root.relativize(file);
                if (relative.equals(OWNER)) {
                    continue;
                }
                String name = relative.toString().replace('\\', '/');
                List<String> lines = read(file);
                for (int index = 0; index < lines.size(); index++) {
                    String line = lines.get(index).strip();
                    if (line.startsWith("*") || line.startsWith("//") || line.startsWith("/*")) {
                        continue;
                    }
                    boolean compared = DASHES.matcher(line).find()
                            || SLASH_STAR.matcher(line).find();
                    var searched = SEARCHED.matcher(line);
                    boolean search = searched.find();
                    String allowed = NOT_MQL.get(name);
                    if (search && allowed != null && allowed.startsWith(lineCall(line, searched.start()))) {
                        search = false;
                    }
                    if (compared || search) {
                        found.add(name + ":" + (index + 1) + ": " + line);
                    }
                }
            }
        }
        assertTrue(files > 50, "the audit read " + files + " files under " + root);
        assertEquals(List.of(), found, "a scanner of MQL text other than MqlText");
    }

    /** The receiver and call a search begins at, such as {@code arg.startsWith("--")}. */
    private static String lineCall(String line, int dot) {
        int start = dot;
        while (start > 0 && Character.isJavaIdentifierPart(line.charAt(start - 1))) {
            start--;
        }
        int end = line.indexOf(')', dot);
        return line.substring(start, end + 1);
    }

    private static List<Path> sources(Path tree) {
        try (Stream<Path> walk = Files.walk(tree)) {
            return walk.filter(path -> {
                        String file = path.getFileName().toString();
                        return file.endsWith(".java") || file.endsWith(".kt");
                    })
                    .sorted()
                    .toList();
        } catch (IOException failure) {
            throw new UncheckedIOException(failure);
        }
    }

    private static List<String> read(Path file) {
        try {
            return Files.readAllLines(file, StandardCharsets.UTF_8);
        } catch (IOException failure) {
            throw new UncheckedIOException(failure);
        }
    }
}
