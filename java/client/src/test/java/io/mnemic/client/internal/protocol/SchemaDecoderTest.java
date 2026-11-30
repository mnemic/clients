// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.PinnedReference;
import io.mnemic.client.schema.Column;
import io.mnemic.client.schema.ResultSchema;
import java.util.HexFormat;
import java.util.List;
import java.util.stream.Stream;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.Arguments;
import org.junit.jupiter.params.provider.MethodSource;

/**
 * Result schemas in the shapes the kit has no case of: an array of arrays of pins sets the pinned flag on its element,
 * the inner {@code ARRAY} whose elements are the pins, and never on that array's own element; and an element field
 * nested in an object element, which is never nullable either.
 */
class SchemaDecoderTest {
    private static final HexFormat HEX = HexFormat.of();

    /** {@code [Id] INT32} and {@code [Lists]}, an array whose element is the given field. */
    private static byte[] lists(String element) {
        return HEX.parseHex("ff01" + "01000000" + "0000" + "0200"
                + "01" + "0200" + "0200" + "4964"
                + "0f" + "0100" + "0500" + "4c69737473"
                + element);
    }

    private static final String ELEMENT = "0700456c656d656e74";

    @Test
    void anArrayOfArraysOfPinsCarriesThePinnedFlagOnItsInnerArray() {
        ResultSchema schema = SchemaDecoder.decode(lists("0f" + "0002" + ELEMENT + "01" + "0000" + ELEMENT), 0);
        Column lists = schema.columns().get(1);
        Column inner = lists.element();
        assertFalse(lists.pinned());
        assertTrue(inner.pinned());
        assertFalse(inner.element().pinned());
        // [Id]: 7, [Lists]: [[PIN(5, 2)], []]
        byte[] row = HEX.parseHex("00" + "09000000" + "07000000"
                + "02000000"
                + "10000000" + "01000000" + "05000000" + "0200000000000000"
                + "04000000" + "00000000");
        Object[] values = new RowDecoder(schema).decode(row, 0).values();
        assertEquals(List.of(List.of(new PinnedReference(5, 2L)), List.of()), values[1]);
    }

    @Test
    void aPinnedElementThatIsNoArrayIsMalformedInAnArrayOfArrays() {
        assertThrows(
                Malformed.class,
                () -> SchemaDecoder.decode(lists("0f" + "0002" + ELEMENT + "01" + "0002" + ELEMENT), 0));
        assertThrows(Malformed.class, () -> SchemaDecoder.decode(lists("01" + "0002" + ELEMENT), 0));
    }

    /**
     * Element fields nested in an {@code OBJECT} element, as a {@code %s} for the flags of the innermost one: an array
     * field's element, an inner array's element, and an object element of an array field.
     */
    static Stream<Arguments> nestedElements() {
        String object = "0e" + "0000" + ELEMENT + "0100" + "0f" + "0100" + "0500" + "496e6e6572";
        return Stream.of(
                Arguments.of("the element of an object element's array", object + "01%s" + ELEMENT),
                Arguments.of(
                        "the inner element of an object element's array",
                        object + "0f0000" + ELEMENT + "01%s" + ELEMENT),
                Arguments.of("an object element of an object element's array", object + "0e%s" + ELEMENT + "0000"));
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("nestedElements")
    void anElementFieldNestedInAnObjectElementIsNeverNullable(String name, String element) {
        assertEquals(
                2,
                SchemaDecoder.decode(lists(element.formatted("0000")), 0)
                        .columns()
                        .size());
        assertThrows(Malformed.class, () -> SchemaDecoder.decode(lists(element.formatted("0100")), 0));
    }
}
