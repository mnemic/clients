// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.protocol.MqlText;
import java.util.Locale;
import org.jspecify.annotations.Nullable;

/**
 * The words of MQL text a connection reads without parsing it: the operation name telemetry reports, the leading
 * keyword that marks a {@code SUBSCRIBE}, and the characters that would continue a name or a parameter. Both words are
 * read from {@link MqlText#leadingWord}, the one scanner of MQL text, which also reads a template's strings, names,
 * comments and arrays, so a comment ends and nests the same way wherever the client reads one.
 */
final class MqlLexer {
    private MqlLexer() {}

    /**
     * The statement's leading word in upper case, such as {@code SUBSCRIBE}, as MQL reads keywords in any case; the
     * whole word, so {@code SUBSCRIBE1} and {@code SUBSCRIBED} are words of their own; {@code null} when the statement
     * begins with none.
     */
    static @Nullable String leadingKeyword(String text) {
        String word = MqlText.leadingWord(text);
        return word == null ? null : word.toUpperCase(Locale.ROOT);
    }

    /**
     * The operation name telemetry reports: past white space, {@code --} line comments and nested block comments, the
     * run of ASCII letters and {@code _} the statement begins with, as it writes them, such as {@code FROM} or
     * {@code insert}, and {@code SUBSCRIBE} for {@code SUBSCRIBE1}; {@code null} when it begins with no such word.
     */
    static @Nullable String operationName(String text) {
        String word = MqlText.leadingWord(text);
        if (word == null) {
            return null;
        }
        int end = 0;
        while (end < word.length() && (word.charAt(end) < '0' || word.charAt(end) > '9')) {
            end++;
        }
        return word.substring(0, end);
    }

    /** Whether a code point would continue a name or a parameter written right before or after it. */
    static boolean isNamePart(int codePoint) {
        return Character.isLetterOrDigit(codePoint) || codePoint == '_' || codePoint == '@' || codePoint == '$';
    }
}
