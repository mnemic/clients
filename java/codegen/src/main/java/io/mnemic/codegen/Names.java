// SPDX-License-Identifier: Apache-2.0
package io.mnemic.codegen;

import io.mnemic.client.MqlNames;
import java.text.Normalizer;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Set;

/** How MQL names become Java names, and how a name is written between brackets in MQL and inside Java text. */
final class Names {
    private Names() {}

    /** Java's keywords and literals, which no name may be. */
    static final Set<String> KEYWORDS = Set.of(
            "abstract",
            "assert",
            "boolean",
            "break",
            "byte",
            "case",
            "catch",
            "char",
            "class",
            "const",
            "continue",
            "default",
            "do",
            "double",
            "else",
            "enum",
            "extends",
            "final",
            "finally",
            "float",
            "for",
            "goto",
            "if",
            "implements",
            "import",
            "instanceof",
            "int",
            "interface",
            "long",
            "native",
            "new",
            "package",
            "private",
            "protected",
            "public",
            "return",
            "short",
            "static",
            "strictfp",
            "super",
            "switch",
            "synchronized",
            "this",
            "throw",
            "throws",
            "transient",
            "try",
            "void",
            "volatile",
            "while",
            "true",
            "false",
            "null",
            "var",
            "yield",
            "record",
            "sealed",
            "permits",
            "non-sealed",
            "when",
            "module",
            "open",
            "exports",
            "requires",
            "_");

    /** The methods every record has, which no component may be named. */
    static final Set<String> RECORD_METHODS =
            Set.of("hashCode", "toString", "equals", "getClass", "notify", "notifyAll", "wait", "clone", "finalize");

    /**
     * The words of a name: runs of letters and digits, apostrophes dropped, split where a lower-case letter or digit
     * meets an upper-case one and where an upper-case run meets a capitalized word, after NFKC normalization.
     */
    static List<String> words(String name, boolean humps) {
        String text = Normalizer.normalize(name, Normalizer.Form.NFKC)
                .replace("'", "")
                .replace("’", "");
        List<String> words = new ArrayList<>();
        StringBuilder word = new StringBuilder();
        int[] points = text.codePoints().toArray();
        for (int index = 0; index < points.length; index++) {
            int point = points[index];
            if (!Character.isLetterOrDigit(point)) {
                flush(words, word);
                continue;
            }
            if (humps && !word.isEmpty() && Character.isUpperCase(point)) {
                int previous = points[index - 1];
                boolean lowerBefore = Character.isLowerCase(previous) || Character.isDigit(previous);
                boolean acronymEnds = Character.isUpperCase(previous)
                        && index + 1 < points.length
                        && Character.isLowerCase(points[index + 1]);
                if (lowerBefore || acronymEnds) {
                    flush(words, word);
                }
            }
            word.appendCodePoint(point);
        }
        flush(words, word);
        return words;
    }

    private static void flush(List<String> words, StringBuilder word) {
        if (!word.isEmpty()) {
            words.add(word.toString());
            word.setLength(0);
        }
    }

    private static String capitalized(String word) {
        int first = word.codePointAt(0);
        return new StringBuilder()
                .appendCodePoint(Character.toUpperCase(first))
                .append(word.substring(Character.charCount(first)))
                .toString();
    }

    /** A type's name: each word capitalized, {@code [Odd Names].[Line items]} becoming {@code OddNamesLineItems}. */
    static String typeName(String... parts) {
        StringBuilder name = new StringBuilder();
        for (String part : parts) {
            for (String word : words(part, false)) {
                name.append(capitalized(word));
            }
        }
        if (name.isEmpty()) {
            return "Unnamed";
        }
        return Character.isJavaIdentifierStart(name.codePointAt(0)) ? name.toString() : "X" + name;
    }

    /**
     * A record component's name: the words in camel case, {@code unit price} becoming {@code unitPrice} and
     * {@code _type} becoming {@code type}; one that starts with a digit gets the prefix {@code field}, and a keyword or a
     * method every record has the suffix {@code _}.
     */
    static String componentName(String column) {
        List<String> words = words(column, true);
        if (words.isEmpty()) {
            return "field";
        }
        StringBuilder name = new StringBuilder(words.get(0).toLowerCase(Locale.ROOT));
        for (String word : words.subList(1, words.size())) {
            name.append(capitalized(word.toLowerCase(Locale.ROOT)));
        }
        String result = Character.isJavaIdentifierStart(name.codePointAt(0)) ? name.toString() : "field" + name;
        return KEYWORDS.contains(result) || RECORD_METHODS.contains(result) ? result + "_" : result;
    }

    /** A constant's name: the words in upper case joined by {@code _}, {@code unitPrice} becoming {@code UNIT_PRICE}. */
    static String constantName(String name, String fallback) {
        List<String> words = words(name, true);
        if (words.isEmpty()) {
            return fallback;
        }
        String result = String.join(
                "_", words.stream().map(word -> word.toUpperCase(Locale.ROOT)).toList());
        return Character.isJavaIdentifierStart(result.codePointAt(0)) ? result : "V_" + result;
    }

    /** The lowest free form of a name in a table of names taken: the name, or it and a number from 2. */
    static String unique(String name, Set<String> taken, String separator) {
        String candidate = name;
        for (int number = 2; !taken.add(candidate); number++) {
            candidate = name + separator + number;
        }
        return candidate;
    }

    /** A new table of names taken, with what is reserved. */
    static Set<String> taken(Set<String> reserved) {
        return new HashSet<>(reserved);
    }

    /**
     * A name between brackets with each {@code ]} doubled, by the client's rule, or the generation fails naming what it
     * is part of, for a name that is empty, white space alone or holds NUL, which no catalog holds.
     */
    static String bracketed(String owner, String name) {
        try {
            return MqlNames.bracket(name);
        } catch (IllegalArgumentException refused) {
            throw new CodegenException(owner + ": " + refused.getMessage());
        }
    }

    /**
     * A name's parts, read by the client's rule: {@code [Ns].[Name]} as the namespace and the name, {@code [Name]} as
     * the name alone, each doubled {@code ]} as one, so {@code [Sales [EU]]].[a]]b]} is {@code Sales [EU]} and
     * {@code a]b}.
     */
    static List<String> parts(String name) {
        List<String> parts;
        try {
            parts = MqlNames.parse(name);
        } catch (IllegalArgumentException refused) {
            parts = List.of();
        }
        if (parts.isEmpty() || parts.size() > 2) {
            throw new CodegenException("'" + name + "' is not a name in the form [Namespace].[Name] or [Name].");
        }
        return parts;
    }

    /** The namespace of a name, or empty for a name without one. */
    static String namespace(String name) {
        List<String> parts = parts(name);
        return parts.size() == 2 ? parts.get(0) : "";
    }

    /** Two names are the same name, compared without regard to case as MQL compares them. */
    static boolean same(String left, String right) {
        return MqlNames.same(left, right);
    }

    /** The folded form of a name, its key in a table. */
    static String key(String name) {
        return MqlNames.fold(name);
    }

    /**
     * A Java string literal of text, holding no control character and no line or paragraph separator as itself, so no
     * tool that breaks lines at U+0085, U+2028 or U+2029, as editors, diffs and JavaScript do, splits it.
     */
    static String literal(String text) {
        StringBuilder literal = new StringBuilder("\"");
        text.codePoints().forEach(point -> {
            switch (point) {
                case '"' -> literal.append("\\\"");
                case '\\' -> literal.append("\\\\");
                case '\n' -> literal.append("\\n");
                case '\r' -> literal.append("\\r");
                case '\t' -> literal.append("\\t");
                default -> {
                    if (point < 0x20
                            || point == 0x7F
                            || (point >= 0x80 && Character.isISOControl(point))
                            || point == 0x2028
                            || point == 0x2029) {
                        literal.append(String.format(Locale.ROOT, "\\u%04x", point));
                    } else {
                        literal.appendCodePoint(point);
                    }
                }
            }
        });
        return literal.append('"').toString();
    }

    /**
     * Text with each character that ends a line, in Java or in a tool that reads the file, as a space: a carriage
     * return, a line feed, U+0085, U+2028 and U+2029.
     */
    private static String oneLine(String text) {
        StringBuilder line = new StringBuilder(text.length());
        for (int index = 0; index < text.length(); index++) {
            char each = text.charAt(index);
            boolean ends = each == '\r' || each == '\n' || each == '\u0085' || each == '\u2028' || each == '\u2029';
            line.append(ends ? ' ' : each);
        }
        return line.toString();
    }

    /**
     * Text for a Javadoc comment: in {@code {@code …}} when it can be, otherwise HTML-escaped in {@code <code>}; never
     * a comment's end, a Unicode escape or a line end.
     */
    static String code(String text) {
        String safe = oneLine(text);
        boolean plain = !safe.contains("*/")
                && !safe.contains("\\")
                && !safe.contains("@")
                && !safe.contains("{")
                && !safe.contains("}");
        if (plain) {
            return "{@code " + safe + "}";
        }
        StringBuilder escaped = new StringBuilder("<code>");
        for (int index = 0; index < safe.length(); index++) {
            char each = safe.charAt(index);
            switch (each) {
                case '&' -> escaped.append("&amp;");
                case '<' -> escaped.append("&lt;");
                case '>' -> escaped.append("&gt;");
                case '@' -> escaped.append("&#64;");
                case '{' -> escaped.append("&#123;");
                case '}' -> escaped.append("&#125;");
                case '*' -> escaped.append("&#42;");
                case '/' -> escaped.append("&#47;");
                case '\\' -> escaped.append("&#92;");
                default -> escaped.append(each);
            }
        }
        return escaped.append("</code>").toString();
    }

    /**
     * Text for a line comment: never a line end, and never a Unicode escape, which a backslash after another one does
     * not start.
     */
    static String comment(String text) {
        return oneLine(text.replace("\\", "\\\\"));
    }
}
