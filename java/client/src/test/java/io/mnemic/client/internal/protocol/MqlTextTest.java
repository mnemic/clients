// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;

import io.mnemic.client.testing.Kit;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.Test;

/**
 * A scanner that reads text in parts, as a statement builder does, stopping where later text could change what it
 * read, decides every offset as one that reads the text whole: what construct it lies in, and what a {@code [} there
 * opens.
 */
class MqlTextTest {
    /** The kit's statements and texts whose ends a part could cut anywhere: strings, comments, words and numbers. */
    private static List<String> texts() {
        List<String> texts = new ArrayList<>();
        for (Map<String, Object> entry : Kit.objects(Kit.load("names.json"), "brackets")) {
            texts.add(Kit.string(entry, "text"));
        }
        texts.add("FROM [S].[T] WHERE [A] = 'it''s' -- note\r AND [B] /* a /* b */ c */ = 12.5 AND [C] = @p1");
        texts.add("UPDATE [S].[T] SET ([X]: [DEFAULTS, -1, --c\n 2], [Y]: [ VECTOR[1]], [Z]: [x], [W]: [ /* */ ])");
        texts.add("UPDATE [S].[T] SET (ALTER [L] (append [1], Insert [[2]] AT 0, REPLACE [ ([K]: [v]) ] AT [I]))");
        texts.add("FROM [a]]b].[[]]] [t] WHERE [t].[Tags][] = [Tags][]]x] AND [O'B] = 1 ORDER BY [x]]]");
        return texts;
    }

    @Test
    void readingInPartsDecidesEveryOffsetAsReadingWhole() {
        for (String text : texts()) {
            for (int split = 0; split <= text.length(); split++) {
                MqlText.Scanner parts = MqlText.scanner();
                parts.advance(text.substring(0, split));
                for (int stop = split; stop <= text.length(); stop++) {
                    MqlText.At whole = MqlText.scanner().at(text, stop);
                    assertEquals(whole, parts.at(text, stop), text + " split at " + split + ", stop " + stop);
                }
            }
        }
    }

    @Test
    void anOffsetWhereABracketStandsInCodeIsWhatTheWholeScanSaysItOpens() {
        for (String text : texts()) {
            for (MqlText.Open open : MqlText.scan(text).opens()) {
                MqlText.At at = MqlText.scanner().at(text, open.at());
                assertEquals(MqlText.State.CODE, at.state(), text);
                assertEquals(open.kind(), at.kind(), text + " at " + open.at());
            }
        }
    }

    /**
     * The leading word is MQL's first token where that is a word, past only what MQL skips between tokens: U+0020 and
     * U+0009 to U+000D, a line comment that a carriage return or a line feed ends, and block comments, nested.
     */
    @Test
    void theLeadingWordIsTheFirstTokenPastWhatMqlSkips() {
        Map<String, String> words = new LinkedHashMap<>();
        words.put("FROM [S].[T]", "FROM");
        words.put("subscribe to [S].[T]", "subscribe");
        words.put("SUBSCRIBE1 TO [S].[T]", "SUBSCRIBE1");
        words.put("SUBSCRIBED TO [S].[T]", "SUBSCRIBED");
        words.put("_tmp_name1 rest", "_tmp_name1");
        words.put("-- a note\rSUBSCRIBE TO [S].[T]", "SUBSCRIBE");
        words.put("-- a note\r\nCOMMIT", "COMMIT");
        words.put("-- a note\nBEGIN", "BEGIN");
        words.put(" /* a /* nested */ note */\tSUBSCRIBE TO [S].[T]", "SUBSCRIBE");
        words.put("\u000b\f\r\n\t FROM", "FROM");
        words.put("Subscribe[S].[T]", "Subscribe");
        for (Map.Entry<String, String> each : words.entrySet()) {
            assertEquals(each.getValue(), MqlText.leadingWord(each.getKey()), each.getKey());
        }
        List<String> none = List.of(
                "",
                "   ",
                "-- only a comment",
                "-- SUBSCRIBE TO [S].[T]",
                "/* SUBSCRIBE */",
                "/* a /* nested */ SUBSCRIBE TO [S].[T]",
                "-- a note\u2028SUBSCRIBE TO [S].[T]",
                "\u00a0SUBSCRIBE TO [S].[T]",
                "\u0085FROM [S].[T]",
                "\u2028FROM [S].[T]",
                "\u3000FROM [S].[T]",
                "[SUBSCRIBE] TO [S].[T]",
                "'SUBSCRIBE'",
                "@SUBSCRIBE",
                "1 + 1",
                "(FROM [S].[T])");
        for (String text : none) {
            assertNull(MqlText.leadingWord(text), text);
        }
    }

    /**
     * Every character of Unicode's White_Space but the six MQL skips, and the characters a language's own space test
     * adds or that look like space, read as a token of their own: a statement that begins with one, before or after
     * the six, begins with no word, none ends a line comment, a first token begins at it, and a trim of a statement
     * keeps it while it takes the six.
     */
    @Test
    void whiteSpaceMqlDoesNotSkipIsATokenOfItsOwn() {
        List<Integer> others = new ArrayList<>(List.of(0x1C, 0x1D, 0x1E, 0x1F, 0x180E, 0x200B, 0x2060, 0xFEFF));
        for (int codePoint = 0; codePoint <= 0x3000; codePoint++) {
            boolean skipped = codePoint == 0x20 || (codePoint >= 0x09 && codePoint <= 0x0D);
            if (Text.isWhiteSpace(codePoint) && !skipped) {
                others.add(codePoint);
            }
        }
        assertEquals(19, others.size() - 8, "White_Space holds 25 characters, six of them MQL's");
        for (int codePoint : others) {
            String character = Character.toString(codePoint);
            String named = String.format("U+%04X", codePoint);
            assertNull(MqlText.leadingWord(character + "SUBSCRIBE TO [S].[T]"), named);
            assertNull(MqlText.leadingWord(" \t\r\n" + character + "FROM [S].[T]"), named);
            assertNull(MqlText.leadingWord("/* note */" + character + "FROM [S].[T]"), named);
            assertNull(MqlText.leadingWord("-- note" + character + "FROM [S].[T]"), named);
            assertEquals(1, MqlText.firstToken(" " + character + "FROM"), named);
            assertEquals(
                    character + "FROM [S].[T]" + character,
                    MqlText.strip("\t \n" + character + "FROM [S].[T]" + character + "\r\n \u000b\f"),
                    named);
        }
    }
}
