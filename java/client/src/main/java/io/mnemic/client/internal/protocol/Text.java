// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.io.UncheckedIOException;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;

/**
 * Text on the wire: strict UTF-8 in both directions, white space as the framing page defines it, and the comparison of
 * names without regard to case.
 */
public final class Text {
    private Text() {}

    /** The table names fold by: Unicode 16.0's simple uppercase mappings, U+0131 and U+017F left out, sorted. */
    private static final String NAME_CASE = "name-case-16.0.0.txt";

    private static final int[] LOWER;
    private static final int[] UPPER;

    static {
        int[] lower = new int[2048];
        int[] upper = new int[2048];
        int count = 0;
        try (InputStream in = Text.class.getResourceAsStream(NAME_CASE)) {
            if (in == null) {
                throw new IllegalStateException("The client's name table " + NAME_CASE + " is missing.");
            }
            BufferedReader lines = new BufferedReader(new InputStreamReader(in, StandardCharsets.UTF_8));
            for (String line = lines.readLine(); line != null; line = lines.readLine()) {
                if (line.isEmpty() || line.startsWith("#")) {
                    continue;
                }
                int separator = line.indexOf(';');
                if (count == lower.length) {
                    lower = Arrays.copyOf(lower, count * 2);
                    upper = Arrays.copyOf(upper, count * 2);
                }
                lower[count] = Integer.parseInt(line, 0, separator, 16);
                upper[count] = Integer.parseInt(line, separator + 1, line.length(), 16);
                count++;
            }
        } catch (IOException failure) {
            throw new UncheckedIOException("The client's name table " + NAME_CASE + " cannot be read.", failure);
        }
        LOWER = Arrays.copyOf(lower, count);
        UPPER = Arrays.copyOf(upper, count);
    }

    /** A code point's simple uppercase mapping by Unicode 16.0 for names, or the code point when it has none. */
    static int nameUpper(int codePoint) {
        if (codePoint < 0x80) {
            return codePoint >= 'a' && codePoint <= 'z' ? codePoint - 0x20 : codePoint;
        }
        int found = Arrays.binarySearch(LOWER, codePoint);
        return found >= 0 ? UPPER[found] : codePoint;
    }

    /**
     * Decodes strict UTF-8, refusing an invalid sequence, an overlong encoding, an encoded surrogate, a code point above
     * U+10FFFF and a sequence cut short; nothing is replaced by U+FFFD.
     *
     * @throws Malformed when the bytes are not strict UTF-8
     */
    public static String decode(byte[] data, int start, int length, String what) {
        int end = start + length;
        int index = start;
        while (index < end) {
            int lead = data[index] & 0xFF;
            if (lead < 0x80) {
                index++;
                continue;
            }
            int count;
            int low = 0x80;
            int high = 0xBF;
            if (lead >= 0xC2 && lead <= 0xDF) {
                count = 1;
            } else if (lead == 0xE0) {
                count = 2;
                low = 0xA0;
            } else if ((lead >= 0xE1 && lead <= 0xEC) || lead == 0xEE || lead == 0xEF) {
                count = 2;
            } else if (lead == 0xED) {
                count = 2;
                high = 0x9F;
            } else if (lead == 0xF0) {
                count = 3;
                low = 0x90;
            } else if (lead >= 0xF1 && lead <= 0xF3) {
                count = 3;
            } else if (lead == 0xF4) {
                count = 3;
                high = 0x8F;
            } else {
                throw Malformed.body(what + " is not strict UTF-8.");
            }
            if (end - index <= count) {
                throw Malformed.body(what + " is not strict UTF-8: a sequence is cut short.");
            }
            int second = data[index + 1] & 0xFF;
            if (second < low || second > high) {
                throw Malformed.body(what + " is not strict UTF-8.");
            }
            for (int next = 2; next <= count; next++) {
                int continuation = data[index + next] & 0xFF;
                if (continuation < 0x80 || continuation > 0xBF) {
                    throw Malformed.body(what + " is not strict UTF-8.");
                }
            }
            index += count + 1;
        }
        return new String(data, start, length, StandardCharsets.UTF_8);
    }

    /**
     * Encodes text as strict UTF-8, refusing text that holds a lone UTF-16 surrogate, which strict UTF-8 cannot carry.
     *
     * @throws IllegalArgumentException when the text holds a lone surrogate
     */
    public static byte[] encode(String text, String what) {
        checkWellFormed(text, what);
        return text.getBytes(StandardCharsets.UTF_8);
    }

    /**
     * Refuses text that holds a lone UTF-16 surrogate.
     *
     * @throws IllegalArgumentException when it does
     */
    public static void checkWellFormed(String text, String what) {
        int length = text.length();
        for (int index = 0; index < length; index++) {
            char unit = text.charAt(index);
            if (Character.isHighSurrogate(unit)) {
                if (index + 1 < length && Character.isLowSurrogate(text.charAt(index + 1))) {
                    index++;
                    continue;
                }
                throw new IllegalArgumentException(what + " holds a lone surrogate, which strict UTF-8 cannot carry.");
            }
            if (Character.isLowSurrogate(unit)) {
                throw new IllegalArgumentException(what + " holds a lone surrogate, which strict UTF-8 cannot carry.");
            }
        }
    }

    /**
     * Whether a code point is white space as the framing page defines it: exactly the Unicode White_Space property,
     * which is neither {@link Character#isWhitespace} (which counts U+001C to U+001F) nor {@link Character#isSpaceChar}.
     */
    public static boolean isWhiteSpace(int codePoint) {
        return (codePoint >= 0x09 && codePoint <= 0x0D)
                || codePoint == 0x20
                || codePoint == 0x85
                || codePoint == 0xA0
                || codePoint == 0x1680
                || (codePoint >= 0x2000 && codePoint <= 0x200A)
                || codePoint == 0x2028
                || codePoint == 0x2029
                || codePoint == 0x202F
                || codePoint == 0x205F
                || codePoint == 0x3000;
    }

    /** Whether text is blank: empty or only white space. */
    public static boolean isBlank(String text) {
        for (int index = 0; index < text.length(); ) {
            int codePoint = text.codePointAt(index);
            if (!isWhiteSpace(codePoint)) {
                return false;
            }
            index += Character.charCount(codePoint);
        }
        return true;
    }

    /**
     * Text with each code point replaced by its simple uppercase mapping of Unicode 16.0, or kept when it has none, and
     * U+0131 and U+017F always kept: the comparison of names without regard to case, the same whatever Unicode version
     * the JDK's own tables are of ({@code result-schema.md#names}). Nothing is normalized or folded beyond that. The
     * mappings are the embedded copy of the repository's {@code unicode/name-case-16.0.0.txt}.
     */
    public static String foldCase(String text) {
        StringBuilder folded = null;
        for (int index = 0; index < text.length(); ) {
            int codePoint = text.codePointAt(index);
            int upper = nameUpper(codePoint);
            if (upper != codePoint && folded == null) {
                folded = new StringBuilder(text.length());
                folded.append(text, 0, index);
            }
            if (folded != null) {
                folded.appendCodePoint(upper);
            }
            index += Character.charCount(codePoint);
        }
        return folded == null ? text : folded.toString();
    }

    /** Whether two names are the same without regard to case. */
    public static boolean sameName(String left, String right) {
        return foldCase(left).equals(foldCase(right));
    }
}
