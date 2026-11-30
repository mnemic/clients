// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.protocol.MqlText;
import io.mnemic.client.internal.protocol.Text;
import java.util.List;

/**
 * How MQL writes and compares names. A name is written in brackets with each {@code ]} doubled, as SQL Server writes
 * one, and every other character, {@code '} and {@code [} included, stands for itself: {@code O'Brien} is
 * {@code [O'Brien]} and {@code a]b} is {@code [a]]b]}. Names compare without regard to case, by the folding of the
 * protocol's names rule, under which {@code [Shop].[Orders]} and {@code [SHOP].[orders]} name one collection. A
 * {@link Row} finds a column, a {@link RecordDecoder} a field and a discriminator its subtype this way;
 * {@link Statement.Builder#name} writes a name between brackets.
 */
public final class MqlNames {
    private MqlNames() {}

    /**
     * A name as MQL text writes it: {@code [}, the name with each {@code ]} doubled, and {@code ]}, such as
     * {@code [Price]}, {@code [O'Brien]} or {@code [a]]b]}.
     *
     * @throws IllegalArgumentException for a name MQL cannot read as one: empty, white space alone, holding NUL or
     *     not well-formed UTF-16
     */
    public static String bracket(String name) {
        return MqlText.bracket(name);
    }

    /**
     * The names of text written as bracketed names joined by {@code .}, as a catalog spells a collection, an enum or a
     * named type: {@code [Shop].[Orders]} is {@code Shop} and {@code Orders}, and {@code [Sales [EU]]].[a]]b]} is
     * {@code Sales [EU]} and {@code a]b}, each doubled {@code ]} read as one.
     *
     * @throws IllegalArgumentException for text that is not such names
     */
    public static List<String> parse(String text) {
        return MqlText.readNames(text);
    }

    /** The folded form of a name, the same for every name MQL takes as this one. */
    public static String fold(String name) {
        return Text.foldCase(name);
    }

    /** Whether two names are one name to MQL. */
    public static boolean same(String left, String right) {
        return fold(left).equals(fold(right));
    }
}
