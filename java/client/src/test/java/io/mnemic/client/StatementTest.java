// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;

import java.util.HashMap;
import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.CsvSource;
import org.junit.jupiter.params.provider.ValueSource;

/**
 * Statements: text with named parameters sent as written, and the builder, which brackets names with each {@code ]}
 * doubled and binds each value as a parameter where the lexer's rules let one stand, inside an array literal included.
 */
class StatementTest {
    @Test
    void textWithParametersIsSentAsWritten() {
        Map<String, Object> parameters = new HashMap<>();
        parameters.put("min", 5);
        parameters.put("none", null);
        Statement statement = Statement.of("FROM [Shop].[Orders] WHERE [Qty] > @min", parameters);
        assertEquals("FROM [Shop].[Orders] WHERE [Qty] > @min", statement.text());
        assertEquals(5, statement.parameters().get("min"));
        assertNull(statement.parameters().get("none"));
    }

    @Test
    void theBuilderBindsEachValueAsAParameter() {
        Statement statement = Statement.builder()
                .text("FROM ")
                .name("Shop", "Orders")
                .text(" WHERE ")
                .name("Item")
                .text(" = ")
                .value("kettle'; DROP DATABASE [shop] --")
                .text(" AND [Qty] IN (")
                .value(1)
                .text(", ")
                .value(2L)
                .text(")")
                .build();
        assertEquals("FROM [Shop].[Orders] WHERE [Item] = @p1 AND [Qty] IN (@p2, @p3)", statement.text());
        assertEquals(
                List.of("p1", "p2", "p3"), List.copyOf(statement.parameters().keySet()));
        assertEquals("kettle'; DROP DATABASE [shop] --", statement.parameters().get("p1"));
    }

    @Test
    void generatedNamesSkipTheNamesAlreadyBound() {
        Statement statement = Statement.builder()
                .parameter("p1", "taken")
                .text("FROM [S].[T] WHERE [A] = @p1 AND [B] = ")
                .value("free")
                .build();
        assertEquals("FROM [S].[T] WHERE [A] = @p1 AND [B] = @p2", statement.text());
        assertThrows(
                IllegalArgumentException.class,
                () -> Statement.builder().parameter("x", 1).parameter("x", 2));
    }

    @Test
    void generatedNamesSkipEveryNameTheTemplatesTextUses() {
        Statement before = Statement.builder()
                .text("FROM [S].[T] WHERE [A] = @p1 AND [B] = ")
                .value("free")
                .parameter("p1", "the application's own")
                .build();
        assertEquals("FROM [S].[T] WHERE [A] = @p1 AND [B] = @p2", before.text());
        assertEquals(Map.of("p1", "the application's own", "p2", "free"), before.parameters());
        Statement after = Statement.builder()
                .text("FROM [S].[T] WHERE [A] = ")
                .value(1)
                .text(" AND [B] = @p1 AND [C] = @p3 AND [D] = ")
                .value(2)
                .parameter("p1", 10)
                .parameter("p3", 30)
                .build();
        assertEquals("FROM [S].[T] WHERE [A] = @p2 AND [B] = @p1 AND [C] = @p3 AND [D] = @p4", after.text());
        assertEquals(Map.of("p1", 10, "p2", 1, "p3", 30, "p4", 2), after.parameters());
        assertThrows(
                IllegalArgumentException.class,
                () -> Statement.builder()
                        .text("FROM [S].[T] WHERE [A] = ")
                        .value(1)
                        .value(2));
    }

    @ParameterizedTest
    @CsvSource(
            delimiter = '|',
            quoteCharacter = '"',
            ignoreLeadingAndTrailingWhitespace = false,
            value = {
                "Orders|[Orders]",
                "ä ö|[ä ö]",
                "a;b--c|[a;b--c]",
                " lead|[ lead]",
                "O'Brien|[O'Brien]",
                "it''s|[it''s]",
                "a'b|[a'b]",
                "a]b|[a]]b]",
                "]|[]]]",
                "a]]b|[a]]]]b]",
                "x[y]z|[x[y]]z]",
                "[|[[]",
                "x].[y|[x]].[y]",
                "Core.Billing|[Core.Billing]"
            })
    void aNameIsBracketedWithEachClosingBracketDoubled(String name, String written) {
        assertEquals(written, Statement.builder().name(name).build().text());
    }

    @ParameterizedTest
    @ValueSource(strings = {"", " ", "\t\n", "　", "nul\u0000", "\uD800", "a\uDC00"})
    void aNameThatIsEmptyWhiteSpaceHoldsNulOrALoneSurrogateIsRefused(String name) {
        assertThrows(IllegalArgumentException.class, () -> Statement.builder().name(name));
    }

    @Test
    void aZeroWidthSpaceIsNoWhiteSpace() {
        assertEquals("[​]", Statement.builder().name("​").build().text());
    }

    @ParameterizedTest
    @ValueSource(
            strings = {
                "FROM [S].[T] WHERE [A] = '",
                "FROM [S].[T] WHERE [A] = 'it''s ",
                "FROM [S].[",
                "FROM [S].[a]]b",
                "FROM [S].[T] -- ",
                "FROM [S].[T] /* ",
                "FROM [S].[T] /* /* */ ",
                "FROM [S].[T] WHERE [A] = x",
                "FROM [S].[T] WHERE [A] = @",
                "FROM [S].[T] WHERE [Tags][",
                "UPDATE [S].[T] SET ([Copy]: [ "
            })
    void aValueWhereNoParameterCanStandIsRefused(String text) {
        assertThrows(
                IllegalArgumentException.class,
                () -> Statement.builder().text(text).value(1));
    }

    @ParameterizedTest
    @ValueSource(
            strings = {
                "FROM [S].[T] WHERE [A] = 'it''s' AND [B] = ",
                "FROM [S].[x[y]]z] WHERE [A] = ",
                "FROM [S].[O'Brien] WHERE [A] = ",
                "FROM [S].[a'b] WHERE [A] = ",
                "FROM [S].[a]]b] WHERE [A] = ",
                "-- note\nFROM [S].[T] WHERE [A] = ",
                "-- note\rFROM [S].[T] WHERE [A] = ",
                "/* a /* nested */ comment */ FROM [S].[T] WHERE [A] = ",
                "FROM [S].[T] WHERE [A] = (",
                "FROM [S].[T] WHERE [A]=",
                "UPDATE [S].[T] SET ([Tags]: [",
                "UPDATE [S].[T] SET ([Tags]: [ ",
                "UPDATE [S].[T] SET ([Tags]: [/* first */ ",
                "UPDATE [S].[T] SET ([Tags]: [1, ",
                "UPDATE [S].[T] SET ([Grid]: [[",
                "UPDATE [S].[T] SET ([Grid]: [[1], [",
                "UPDATE [S].[T] SET (ALTER [Tags] (APPEND [",
                "UPDATE [S].[T] SET (ALTER [Tags] (DELETE AT 0, insert [",
                "UPDATE [S].[T] SET (ALTER [Tags] (REPLACE [",
                "UPDATE [S].[T] SET ([V]: VECTOR[",
                "INSERT INTO [S].[T] ([Docs]: [([K]: "
            })
    void aValueWhereAParameterCanStandIsBound(String text) {
        assertEquals(
                text + "@p1", Statement.builder().text(text).value(1).build().text());
    }

    @Test
    void valuesGoInsideAnArrayLiteral() {
        Statement statement = Statement.builder()
                .text("UPDATE [S].[T] SET ([Tags]: [")
                .value("a")
                .text(", ")
                .value("b")
                .text("], ALTER [Grid] (APPEND [[")
                .value(1)
                .text("]], INSERT [")
                .value(2)
                .text("] AT 0, REPLACE [")
                .value(3)
                .text("] AT 1)) WHERE [Id] = ")
                .value(7)
                .build();
        assertEquals(
                "UPDATE [S].[T] SET ([Tags]: [@p1, @p2], ALTER [Grid] (APPEND [[@p3]], INSERT [@p4] AT 0, "
                        + "REPLACE [@p5] AT 1)) WHERE [Id] = @p6",
                statement.text());
        assertEquals(
                List.of("a", "b", 1, 2, 3, 7),
                List.copyOf(statement.parameters().values()));
    }

    @Test
    void aNameAfterAColonThatBeginsAsAValueIsAFieldCopyInParentheses() {
        assertEquals(
                "UPDATE [S].[T] SET ([Copy]: ([1st]), [Flag]: ([True].[x]), [Other]: [Source], [Close]:([]]]))",
                Statement.builder()
                        .text("UPDATE ")
                        .name("S", "T")
                        .text(" SET ([Copy]: ")
                        .name("1st")
                        .text(", [Flag]: ")
                        .name("True", "x")
                        .text(", [Other]: ")
                        .name("Source")
                        .text(", [Close]:")
                        .name("]")
                        .text(")")
                        .build()
                        .text());
    }

    @ParameterizedTest
    @ValueSource(
            strings = {
                "UPDATE [S].[T] SET ([Tags]: [",
                "UPDATE [S].[T] SET ([Tags]: [1, ",
                "CREATE COLLECTION [S].[T] WITH SCHEMA ([Tags] ARRAY STRING DEFAULT ",
                "UPDATE [S].[T] SET (ALTER [Tags] (APPEND ",
                "FROM [S].[T] WHERE [A] = 'open",
                "FROM [S].[T] -- "
            })
    void aNameWhereABracketOpensAnArrayOrNoNameCanStandIsRefused(String text) {
        assertThrows(
                IllegalArgumentException.class,
                () -> Statement.builder().text(text).name("x"));
    }

    @Test
    void aNameHoldingAnApostropheOrADoubledBracketHidesNoParameterAfterIt() {
        Statement statement = Statement.builder()
                .text("FROM [S].[O'Brien] WHERE [A] = @p1 AND [x]]y] = @p2 AND [B] = ")
                .value("free")
                .parameter("p1", 1)
                .parameter("p2", 2)
                .build();
        assertEquals("FROM [S].[O'Brien] WHERE [A] = @p1 AND [x]]y] = @p2 AND [B] = @p3", statement.text());
    }

    @Test
    void aParameterInAStringANameOrACommentIsNoneTheTextUses() {
        Statement statement = Statement.builder()
                .text("FROM [S].[@p1] WHERE [A] = '@p2' /* @p3 */ AND [B] = ")
                .value("free")
                .text(" -- @p4")
                .build();
        assertEquals("FROM [S].[@p1] WHERE [A] = '@p2' /* @p3 */ AND [B] = @p1 -- @p4", statement.text());
    }

    @Test
    void textThatTouchesAValueIsRefused() {
        Statement.Builder builder =
                Statement.builder().text("FROM [S].[T] WHERE [A] = ").value(1);
        assertThrows(IllegalArgumentException.class, () -> builder.text("x"));
        assertThrows(IllegalArgumentException.class, () -> builder.text("").text("x"));
        assertEquals("FROM [S].[T] WHERE [A] = @p1 ", builder.text(" ").build().text());
    }

    @ParameterizedTest
    @ValueSource(strings = {"]] = ", "])", "]"})
    void textThatContinuesTheNameBeforeItIsRefused(String text) {
        assertThrows(
                IllegalArgumentException.class,
                () -> Statement.builder().text("FROM [S].[T] WHERE ").name("a").text(text));
        assertThrows(
                IllegalArgumentException.class,
                () -> Statement.builder()
                        .text("FROM [S].[T] WHERE ")
                        .name("a")
                        .text("")
                        .text(text));
        assertEquals(
                "UPDATE [S].[T] SET ([V]: [1 + [a] ])",
                Statement.builder()
                        .text("UPDATE [S].[T] SET ([V]: [1 + ")
                        .name("a")
                        .text(" ])")
                        .build()
                        .text());
    }

    @ParameterizedTest
    @ValueSource(
            strings = {"FROM [S].[T] WHERE [A] = 'open", "FROM [S].[open", "FROM [S].[a]]", "FROM [S].[T] /* open"})
    void aStatementThatEndsInsideAStringANameOrABlockCommentIsRefused(String text) {
        assertThrows(
                IllegalArgumentException.class,
                () -> Statement.builder().text(text).build());
    }

    @Test
    void theOperationNameIsTheLeadingRunOfLettersAndUnderscoresAsWritten() {
        Map<String, String> names = Map.of(
                "FROM [S].[T]", "FROM",
                "insert INTO [S].[T] ([Id]: 1)", "insert",
                "  -- a comment\n\t/* outer /* inner */ still */ BEGIN TRANSACTION", "BEGIN",
                "-- a comment ends at a carriage return\rCOMMIT", "COMMIT",
                "_tmp_name1 rest", "_tmp_name",
                "Subscribe[S].[T]", "Subscribe",
                "SUBSCRIBE1 TO [S].[T]", "SUBSCRIBE",
                "\u000b-- MQL skips a vertical tab\r\n/**/FROM [S].[T]", "FROM");
        names.forEach((text, name) -> assertEquals(name, MqlLexer.operationName(text), text));
    }

    /** Text MQL reads as beginning with no word, white space MQL does not skip between tokens included. */
    @ParameterizedTest
    @ValueSource(
            strings = {
                "",
                "   ",
                "@@@",
                "1 + 1",
                "-- only a comment",
                "/* only */ (FROM [S].[T])",
                "/* unclosed FROM [S].[T]",
                "\u00a0FROM [S].[T]",
                "\u0085FROM [S].[T]",
                "\u3000FROM [S].[T]"
            })
    void aStatementThatBeginsWithNoWordHasNoOperationName(String text) {
        assertNull(MqlLexer.operationName(text));
    }
}
