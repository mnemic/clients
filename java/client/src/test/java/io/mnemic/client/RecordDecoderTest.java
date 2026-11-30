// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertAll;
import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.RecordDecoder.Field;
import io.mnemic.client.RecordDecoder.Kind;
import io.mnemic.client.internal.protocol.Event;
import io.mnemic.client.schema.Column;
import io.mnemic.client.schema.ResultSchema;
import io.mnemic.client.testing.FakeEngine;
import io.mnemic.client.testing.FakeServer;
import java.math.BigDecimal;
import java.time.OffsetDateTime;
import java.util.Arrays;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.function.Supplier;
import org.jspecify.annotations.Nullable;
import org.junit.jupiter.api.Test;

/** Rows and objects into records, refusing a row or object of another shape. */
class RecordDecoderTest {
    record Item(int id, @Nullable String text) {
        static final RecordDecoder<Item> DECODER = RecordDecoder.of(
                "Item",
                List.of(Field.of("Id", Kind.INT32), Field.nullable("Text", Kind.STRING)),
                values -> new Item(values.get(0), values.get(1)));
    }

    record Wide(long id, String text) {
        static final RecordDecoder<Wide> DECODER = RecordDecoder.of(
                "Wide",
                List.of(Field.of("Id", Kind.INT64), Field.of("Text", Kind.STRING)),
                values -> new Wide(values.get(0), values.get(1)));
    }

    enum Status {
        PAID(2);

        final int value;

        Status(int value) {
            this.value = value;
        }

        static Status of(Integer value) {
            for (Status each : values()) {
                if (each.value == value) {
                    return each;
                }
            }
            throw new IllegalArgumentException("No member has " + value);
        }
    }

    record Line(String sku, int qty) {
        static final RecordDecoder<Line> DECODER = RecordDecoder.of(
                "Line",
                List.of(Field.of("Sku", Kind.STRING), Field.of("Qty", Kind.INT32)),
                values -> new Line(values.get(0), values.get(1)));
    }

    @SuppressWarnings("ArrayRecordComponent") // A VECTOR is a float[], as the client decodes it.
    record Order(
            Status status,
            @Nullable List<Status> statuses,
            @Nullable List<Line> lines,
            @Nullable List<List<Integer>> matrix,
            float @Nullable [] embedding,
            BigDecimal total) {
        static final RecordDecoder<Order> DECODER = RecordDecoder.of(
                "Order",
                List.of(
                        Field.of("Status", Kind.INT32).as(value -> Status.of((Integer) value)),
                        Field.nullable("Statuses", Kind.INT32).array(1).as(value -> Status.of((Integer) value)),
                        Field.nullable("Lines", Kind.OBJECT).array(1).as(Line.DECODER::decodeObject),
                        Field.nullable("Matrix", Kind.INT32).array(2),
                        Field.nullable("Embedding", Kind.VECTOR),
                        Field.of("Total", Kind.DECIMAL)),
                values -> new Order(
                        values.get(0), values.get(1), values.get(2), values.get(3), values.get(4), values.get(5)));
    }

    sealed interface Part permits Solar, Wind {
        static final RecordDecoder<Part> DECODER = RecordDecoder.variants(
                "Part",
                "_type",
                List.of(RecordDecoder.variant("solar", Solar.DECODER), RecordDecoder.variant("wind", Wind.DECODER)));
    }

    record Solar(String type, @Nullable BigDecimal efficiency) implements Part {
        static final RecordDecoder<Solar> DECODER = RecordDecoder.of(
                "Solar",
                List.of(
                        Field.of("_type", Kind.STRING),
                        Field.nullable("Efficiency", Kind.DECIMAL).extension()),
                values -> new Solar(values.get(0), values.get(1)));
    }

    record Wind(String type, @Nullable Integer blades) implements Part {
        static final RecordDecoder<Wind> DECODER = RecordDecoder.of(
                "Wind",
                List.of(
                        Field.of("_type", Kind.STRING),
                        Field.nullable("Blades", Kind.INT32).extension()),
                values -> new Wind(values.get(0), values.get(1)));
    }

    private static Map<String, @Nullable Object> object(@Nullable Object... pairs) {
        Map<String, @Nullable Object> map = new LinkedHashMap<>();
        for (int index = 0; index < pairs.length; index += 2) {
            map.put((String) pairs[index], pairs[index + 1]);
        }
        return map;
    }

    @Test
    void aRowOfTheRecordsShapeDecodesAndOneOfAnotherIsRefusedNamingWhatDiffers() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = Mnemic.connect(server.url("shop"))) {
            try (Rows rows = connection.query("ROWS 2")) {
                assertEquals(List.of(new Item(0, "row 0"), new Item(1, "row 1")), rows.toList(Item.DECODER));
            }
            assertEquals(
                    new Item(0, "row 0"),
                    connection.execute("ROWS 1").rows(Item.DECODER).get(0));
            try (Rows rows = connection.query("ROWS 3")) {
                assertEquals(3, rows.stream(Item.DECODER).count());
            }
            ShapeException wide = assertThrows(
                    ShapeException.class, () -> connection.execute("ROWS 1").rows(Wide.DECODER));
            assertEquals("Wide.Id is an Integer 0, not an INT64 Long.", wide.getMessage());
            RecordDecoder<Item> fewer = RecordDecoder.of(
                    "Fewer", List.of(Field.of("Id", Kind.INT32)), values -> new Item(values.get(0), null));
            assertEquals(
                    "A row for Fewer has the column Text, which the record does not.",
                    assertThrows(
                                    ShapeException.class,
                                    () -> connection.execute("ROWS 1").rows(fewer))
                            .getMessage());
            RecordDecoder<Item> more = RecordDecoder.of(
                    "More",
                    List.of(Field.of("Id", Kind.INT32), Field.of("Text", Kind.STRING), Field.of("Meta", Kind.OBJECT)),
                    values -> new Item(values.get(0), values.get(1)));
            assertEquals(
                    "A row for More lacks the column Meta.",
                    assertThrows(
                                    ShapeException.class,
                                    () -> connection.execute("ROWS 1").rows(more))
                            .getMessage());
        }
    }

    @Test
    void anEnumValueNoMemberNamesIsRefusedAsAnotherShape() {
        ShapeException refused = assertThrows(
                ShapeException.class,
                () -> Order.DECODER.decodeObject(object(
                        "Status",
                        7,
                        "Statuses",
                        List.of(2, 9),
                        "Lines",
                        null,
                        "Matrix",
                        null,
                        "Embedding",
                        null,
                        "Total",
                        BigDecimal.ONE)));
        assertTrue(refused.getMessage().startsWith("Order.Status "), refused.getMessage());
        assertTrue(refused.getMessage().contains("No member has 7"), refused.getMessage());
        assertInstanceOf(IllegalArgumentException.class, refused.getCause());
    }

    @Test
    void anObjectDecodesWithItsEnumsListsAndNestedRecords() {
        Order order = Order.DECODER.decodeObject(object(
                "Status",
                2,
                "Statuses",
                List.of(2, 2),
                "Lines",
                List.of(object("Sku", "A-1", "Qty", 3)),
                "Matrix",
                List.of(List.of(1, 2), List.of()),
                "Embedding",
                new float[] {1, 2},
                "Total",
                new BigDecimal("12.50")));
        assertEquals(Status.PAID, order.status());
        assertEquals(List.of(Status.PAID, Status.PAID), order.statuses());
        assertEquals(List.of(new Line("A-1", 3)), order.lines());
        assertEquals(List.of(List.of(1, 2), List.of()), order.matrix());
        assertArrayEquals(new float[] {1, 2}, order.embedding());
        Order empty = Order.DECODER.decodeObject(object(
                "Status",
                2,
                "Statuses",
                null,
                "Lines",
                null,
                "Matrix",
                null,
                "Embedding",
                null,
                "Total",
                BigDecimal.ONE));
        assertNull(empty.lines());
        assertEquals(
                "Order.Total is NULL, which its field is not.",
                assertThrows(
                                ShapeException.class,
                                () -> Order.DECODER.decodeObject(object(
                                        "Status",
                                        2,
                                        "Statuses",
                                        null,
                                        "Lines",
                                        null,
                                        "Matrix",
                                        null,
                                        "Embedding",
                                        null,
                                        "Total",
                                        null)))
                        .getMessage());
        assertEquals(
                "Order.Matrix[0][1] is a String \"x\", not an INT32 Integer.",
                assertThrows(
                                ShapeException.class,
                                () -> Order.DECODER.decodeObject(object(
                                        "Status",
                                        2,
                                        "Statuses",
                                        null,
                                        "Lines",
                                        null,
                                        "Matrix",
                                        List.of(Arrays.asList(1, "x")),
                                        "Embedding",
                                        null,
                                        "Total",
                                        BigDecimal.ONE)))
                        .getMessage());
        assertEquals(
                "Line has the field Count, which the record does not.",
                assertThrows(ShapeException.class, () -> Line.DECODER.decodeObject(object("Sku", "A-1", "Count", 3)))
                        .getMessage());
        assertEquals(
                "Line is a String \"A-1\", not an OBJECT's Map.",
                assertThrows(ShapeException.class, () -> Line.DECODER.decodeObject("A-1"))
                        .getMessage());
    }

    /** An object of {@link Order}'s shape, every array NULL, with one field's value replaced. */
    private static Map<String, @Nullable Object> order(String field, @Nullable Object value) {
        Map<String, @Nullable Object> order = object(
                "Status",
                2,
                "Statuses",
                null,
                "Lines",
                null,
                "Matrix",
                null,
                "Embedding",
                null,
                "Total",
                BigDecimal.ONE);
        order.put(field, value);
        return order;
    }

    private static String refusal(RecordDecoder<?> decoder, Map<String, @Nullable Object> object) {
        return assertThrows(ShapeException.class, () -> decoder.decodeObject(object))
                .getMessage();
    }

    /**
     * No element of an {@code ARRAY} is NULL, at any level, of any kind and before any conversion runs, and no conversion
     * makes one NULL, while the array itself is NULL only where its field allows; an empty array is a value, an empty
     * list, never NULL, and NULL is never an empty list.
     */
    @Test
    void anArraysElementIsNeverNullAndAnEmptyArrayIsNoNull() {
        String element = " is NULL, which an element of an ARRAY is not.";
        assertEquals("Order.Statuses[1]" + element, refusal(Order.DECODER, order("Statuses", Arrays.asList(2, null))));
        assertEquals("Order.Lines[0]" + element, refusal(Order.DECODER, order("Lines", Arrays.asList((Object) null))));
        assertEquals(
                "Order.Matrix[0]" + element, refusal(Order.DECODER, order("Matrix", Arrays.asList((Object) null))));
        assertEquals(
                "Order.Matrix[1][0]" + element,
                refusal(Order.DECODER, order("Matrix", List.of(List.of(), Arrays.asList((Object) null)))));

        Map<String, @Nullable Object> empties = order("Statuses", List.of());
        empties.put("Lines", List.of());
        empties.put("Matrix", List.of(List.of()));
        Order empty = Order.DECODER.decodeObject(empties);
        assertEquals(List.of(), empty.statuses());
        assertEquals(List.of(), empty.lines());
        assertEquals(List.of(List.of()), empty.matrix());
        assertNull(Order.DECODER.decodeObject(order("Statuses", null)).statuses());

        record Tagged(List<String> tags) {}
        RecordDecoder<Tagged> tagged = RecordDecoder.of(
                "Tagged", List.of(Field.of("Tags", Kind.STRING).array(1)), values -> new Tagged(values.get(0)));
        assertEquals(new Tagged(List.of()), tagged.decodeObject(object("Tags", List.of())));
        assertEquals("Tagged.Tags is NULL, which its field is not.", refusal(tagged, object("Tags", null)));

        RecordDecoder<Tagged> lost = RecordDecoder.of(
                "Lost",
                List.of(Field.of("Tags", Kind.STRING).array(2).as(value -> value.equals("gone") ? null : value)),
                values -> new Tagged(values.get(0)));
        assertEquals(
                "Lost.Tags[0][1] is a String \"gone\", which its field converts to NULL, which an element of an ARRAY"
                        + " is not.",
                refusal(lost, object("Tags", List.of(List.of("kept", "gone")))));
    }

    @Test
    void aPolymorphicValueDecodesAsTheSubtypeItsDiscriminatorNamesWithoutRegardToCase() {
        assertEquals(new Wind("Wind", 3), Part.DECODER.decodeObject(object("_type", "Wind", "Blades", 3)));
        assertInstanceOf(Solar.class, Part.DECODER.decodeObject(object("_type", "solar", "Efficiency", null)));
        assertEquals(
                "Part: the discriminator _type is 'tidal', which names no subtype.",
                assertThrows(ShapeException.class, () -> Part.DECODER.decodeObject(object("_type", "tidal")))
                        .getMessage());
    }

    /**
     * A row of a result's columns, each declared a {@code STRING} (the decoder reads the values, never the declarations),
     * with a polymorphic collection's subtype fields as its extension, or none.
     */
    private static Row row(
            List<String> columns, List<@Nullable Object> values, @Nullable Map<String, @Nullable Object> extension) {
        List<Column> declared = columns.stream()
                .map(name -> new Column(
                        name,
                        MqlType.STRING,
                        0,
                        false,
                        0,
                        List.of(),
                        null,
                        null,
                        null,
                        null,
                        null,
                        List.of(),
                        null,
                        null,
                        List.of()))
                .toList();
        return new Row(
                new Row.Shape(new ResultSchema(1, 0, declared, null, null)),
                new Event.DecodedRow(values.toArray(), extension),
                0);
    }

    /** A refusal the decoder makes, and the message that names where the row or object differs. */
    private record Refusal(String what, Supplier<?> decode, String message) {}

    /**
     * A decoder refuses at the first difference it finds, in the conventions' order, and names only that place: a
     * polymorphic value's discriminator; then a column, in the row's order (a collection row's own columns, then its
     * subtype fields), whose field an earlier column took or that no field takes; then the first field, in the model's
     * order, that no column fills; then the values, field by field in the model's order, an object's or an array
     * element's the same way, depth first. A column finds the field of exactly its name, or else of its name as MQL
     * compares names, and a discriminator is the column of exactly its name, or else the first of its name so.
     */
    @Test
    void aDecoderRefusesAtTheFirstDifferenceInTheConventionsOrderAndNamesOnlyIt() {
        Map<String, @Nullable Object> nested = order("Lines", List.of(object("Qty", "x", "Sku", 1, "Count", 1)));
        nested.put("Total", null);
        Map<String, @Nullable Object> statuses = order("Statuses", Arrays.asList(2, null));
        statuses.put("Total", null);
        Map<String, @Nullable Object> embedding = order("Embedding", "x");
        embedding.put("Total", null);
        Map<String, @Nullable Object> member = order("Status", 7);
        member.put("Total", null);
        List<Refusal> refusals = List.of(
                new Refusal(
                        "a row's missing discriminator, before its other columns",
                        () -> Part.DECODER.decode(row(List.of("Blades", "Extra"), List.of(3, 1), Map.of())),
                        "A row for Part has no discriminator _type."),
                new Refusal(
                        "an object's missing discriminator",
                        () -> Part.DECODER.decodeObject(object("Blades", 3)),
                        "Part has no discriminator _type."),
                new Refusal(
                        "a NULL discriminator, before a column no field takes",
                        () -> Part.DECODER.decodeObject(object("_type", null, "Extra", 1)),
                        "Part: the discriminator _type is NULL, not a name."),
                new Refusal(
                        "a discriminator that is no STRING",
                        () -> Part.DECODER.decodeObject(object("_type", 7)),
                        "Part: the discriminator _type is an Integer 7, not a name."),
                new Refusal(
                        "a discriminator that names no subtype, before a column no field takes",
                        () -> Part.DECODER.decodeObject(object("_type", "tidal", "Extra", 1)),
                        "Part: the discriminator _type is 'tidal', which names no subtype."),
                new Refusal(
                        "an object's discriminator of exactly its name, before a later one of its name by the comparison",
                        () -> Part.DECODER.decodeObject(object("_type", "solar", "_TYPE", "wind")),
                        "Solar repeats the field _type as the field _TYPE."),
                new Refusal(
                        "an object's first discriminator by the comparison, when none has exactly its name",
                        () -> Part.DECODER.decodeObject(object("_TYPE", "wind", "_Type", "solar")),
                        "Wind repeats the field _type as the field _Type."),
                new Refusal(
                        "a row's discriminator of exactly its name, after one of its name by the comparison",
                        () -> Part.DECODER.decode(row(List.of("_TYPE", "_type"), List.of("wind", "solar"), Map.of())),
                        "A row for Solar repeats the field _type as the column _type."),
                new Refusal(
                        "a row's first discriminator by the comparison, when none has exactly its name",
                        () -> Part.DECODER.decode(row(List.of("_Type", "_TYPE"), List.of("wind", "solar"), Map.of())),
                        "A row for Wind repeats the field _type as the column _TYPE."),
                new Refusal(
                        "a column no field takes, before a field no column fills",
                        () -> Line.DECODER.decodeObject(object("Sku", "A-1", "Count", 3)),
                        "Line has the field Count, which the record does not."),
                new Refusal(
                        "the first column no field takes, in the row's order",
                        () -> Line.DECODER.decodeObject(object("Size", 1, "Sku", "A-1", "Count", 3, "Qty", 1)),
                        "Line has the field Size, which the record does not."),
                new Refusal(
                        "a column whose field an earlier column took by the comparison, before a column no field takes",
                        () -> Line.DECODER.decodeObject(object("Sku", "A-1", "sKU", "A-2", "Count", 3, "Qty", 1)),
                        "Line repeats the field Sku as the field sKU."),
                new Refusal(
                        "the column of a field's exact name, after one that took the field by the comparison",
                        () -> Line.DECODER.decodeObject(object("sku", "A-1", "Sku", "A-2", "Qty", 1)),
                        "Line repeats the field Sku as the field Sku."),
                new Refusal(
                        "a column no field takes, before a later column whose field an earlier one took",
                        () -> Line.DECODER.decodeObject(object("Count", 3, "Sku", "A-1", "sku", "A-2", "Qty", 1)),
                        "Line has the field Count, which the record does not."),
                new Refusal(
                        "a row's own column no field takes, before its subtype fields",
                        () -> Wind.DECODER.decode(
                                row(List.of("_type", "Extra"), List.of("wind", 1), object("Other", 1, "Blades", 3))),
                        "A row for Wind has the column Extra, which the record does not."),
                new Refusal(
                        "a subtype field no field takes, before a field no column fills",
                        () -> Wind.DECODER.decode(row(List.of("_type"), List.of("wind"), object("Other", 1))),
                        "A row for Wind has the subtype field Other, which the record does not."),
                new Refusal(
                        "a subtype field of a row whose record has none",
                        () -> Item.DECODER.decode(row(List.of("Id", "Text"), List.of(1, "x"), object("Blades", 3))),
                        "A row for Item has the subtype field Blades, which the record does not."),
                new Refusal(
                        "a subtype field of the record that a row without subtype fields lacks",
                        () -> Wind.DECODER.decode(row(List.of("_type"), List.of("wind"), null)),
                        "A row for Wind lacks the subtype field Blades."),
                new Refusal(
                        "the first field, in the model's order, that no column fills, before any value",
                        () -> Order.DECODER.decodeObject(object("Total", null, "Status", "x")),
                        "Order lacks the field Statuses."),
                new Refusal(
                        "a row's first own field no column fills",
                        () -> Item.DECODER.decode(row(List.of("Text"), List.of("x"), null)),
                        "A row for Item lacks the column Id."),
                new Refusal(
                        "the values in the model's order, not the row's",
                        () -> Line.DECODER.decodeObject(object("Qty", "x", "Sku", 1)),
                        "Line.Sku is an Integer 1, not a STRING String."),
                new Refusal(
                        "a value of another type, before a later field's NULL",
                        () -> Order.DECODER.decodeObject(embedding),
                        "Order.Embedding is a String \"x\", not a VECTOR float[]."),
                new Refusal(
                        "an enum value no member names, before a later field's NULL",
                        () -> Order.DECODER.decodeObject(member),
                        "Order.Status is an Integer 7, which its field refuses: No member has 7"),
                new Refusal(
                        "an array's NULL element, before a later field's NULL",
                        () -> Order.DECODER.decodeObject(statuses),
                        "Order.Statuses[1] is NULL, which an element of an ARRAY is not."),
                new Refusal(
                        "an object's names before its values, depth first, before a later field's NULL",
                        () -> Order.DECODER.decodeObject(nested),
                        "Line has the field Count, which the record does not."));
        assertAll(refusals.stream().map(refusal -> () -> {
            ShapeException refused = assertThrows(ShapeException.class, refusal.decode()::get, refusal.what());
            assertEquals(refusal.message(), refused.getMessage(), refusal.what());
        }));
    }

    /** A column takes the field of its name as MQL compares names, in a row and in an object alike. */
    @Test
    void aColumnFillsTheFieldOfItsNameAsMqlComparesNames() {
        assertEquals(new Line("A-1", 2), Line.DECODER.decodeObject(object("sku", "A-1", "qTY", 2)));
        assertEquals(new Item(1, "x"), Item.DECODER.decode(row(List.of("ID", "text"), List.of(1, "x"), null)));
        assertEquals(
                new Wind("wind", 3), Part.DECODER.decode(row(List.of("_TYPE"), List.of("wind"), object("blades", 3))));
    }

    /**
     * A model whose two fields are one name as MQL compares names, exactly or not, a subtype's own field and a field
     * every subtype has included, or whose two subtypes are, is refused when its decoder is made, before it decodes
     * anything.
     */
    @Test
    void aModelThatNamesAColumnTwiceIsRefusedWhenItsDecoderIsMade() {
        Map<String, Supplier<?>> models = new LinkedHashMap<>();
        models.put(
                "Twice names the field Sku twice.",
                () -> RecordDecoder.of(
                        "Twice", List.of(Field.of("Sku", Kind.STRING), Field.of("Sku", Kind.STRING)), values -> 0));
        models.put(
                "Folded names the field sKU twice.",
                () -> RecordDecoder.of(
                        "Folded", List.of(Field.of("Sku", Kind.STRING), Field.of("sKU", Kind.INT32)), values -> 0));
        models.put(
                "Subtyped names the field KIND twice.",
                () -> RecordDecoder.of(
                        "Subtyped",
                        List.of(
                                Field.of("_type", Kind.STRING),
                                Field.of("Kind", Kind.STRING),
                                Field.nullable("KIND", Kind.INT32).extension()),
                        values -> 0));
        models.put(
                "Parts names the subtype SOLAR twice.",
                () -> RecordDecoder.variants(
                        "Parts",
                        "_type",
                        List.of(
                                RecordDecoder.variant("solar", Solar.DECODER),
                                RecordDecoder.variant("SOLAR", Wind.DECODER))));
        for (Map.Entry<String, Supplier<?>> model : models.entrySet()) {
            IllegalArgumentException refused =
                    assertThrows(IllegalArgumentException.class, model.getValue()::get, model.getKey());
            assertEquals(model.getKey(), refused.getMessage());
        }
    }

    @Test
    void metaDecodesFromItsObject() {
        OffsetDateTime at = OffsetDateTime.parse("2024-06-15T08:30:00Z");
        Meta meta = Meta.DECODER.decodeObject(object(
                "ValidFrom",
                null,
                "ValidTo",
                null,
                "Revision",
                3L,
                "CreatedBy",
                null,
                "Sealed",
                false,
                "CreatedAt",
                at,
                "SchemaVersion",
                1));
        assertEquals(3, meta.revision());
        assertEquals(at, meta.createdAt());
        assertNull(meta.validFrom());
    }

    @Test
    void aCollectionDescriptorRunsFromItsCollectionAndDecodesEveryRow() throws Exception {
        FakeEngine engine = new FakeEngine();
        CollectionDescriptor<Item> items =
                new CollectionDescriptor<>("[Shop].[Items]", "Id", false, null, Item.DECODER);
        assertEquals("FROM [Shop].[Items]", items.from());
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            assertEquals(List.of(), items.query(connection, "WHERE [Id] = @id", Map.of("id", 1)));
            assertEquals("FROM [Shop].[Items] WHERE [Id] = @id", engine.statements.get(0));
        }
    }

    /**
     * A descriptor trims its clauses of the white space MQL skips between tokens, U+0020 and U+0009 to U+000D, and of no
     * other character, so text the server would refuse, a U+3000 or a U+001C before a clause among it, reaches the
     * server as it was written; clauses of those six alone are none.
     */
    @Test
    void aDescriptorTrimsItsClausesOfTheWhiteSpaceMqlSkipsAndNoOther() {
        CollectionDescriptor<Item> items =
                new CollectionDescriptor<>("[Shop].[Items]", "Id", false, null, Item.DECODER);
        Map<String, String> statements = new LinkedHashMap<>();
        statements.put("", "FROM [Shop].[Items]");
        statements.put(" \t\r\n\u000b\f", "FROM [Shop].[Items]");
        statements.put("\n\tORDER BY [Id]\r\n", "FROM [Shop].[Items] ORDER BY [Id]");
        statements.put("　ORDER BY [Id]", "FROM [Shop].[Items] 　ORDER BY [Id]");
        statements.put("ORDER BY [Id] ", "FROM [Shop].[Items] ORDER BY [Id] ");
        statements.put("\u001c", "FROM [Shop].[Items] \u001c");
        statements.put(" ", "FROM [Shop].[Items]  ");
        statements.put(" -- a note\n", "FROM [Shop].[Items] -- a note");
        for (Map.Entry<String, String> each : statements.entrySet()) {
            assertEquals(
                    each.getValue(),
                    items.statement(each.getKey(), Map.of()).text(),
                    "the clauses " + each.getKey().codePoints().boxed().toList());
        }
    }
}
