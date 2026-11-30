// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.testing;

import io.mnemic.client.Decimals;
import io.mnemic.client.MqlType;
import io.mnemic.client.PinnedReference;
import io.mnemic.client.internal.protocol.Text;
import io.mnemic.client.schema.Column;
import io.mnemic.client.schema.Subtype;
import java.math.BigDecimal;
import java.time.LocalDate;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.UUID;

/**
 * The kit's canonical values: each MQL type's one JSON form, read into the Java value the client decodes the type to,
 * and compared as the conformance page compares values: floats by their bits with any NaN matching any NaN, a DECIMAL
 * by its sign, unscaled integer and scale, a DATETIME by its instant and offset.
 */
public final class KitValues {
    private KitValues() {}

    /** The Java value of a kit value of an MQL type, named as the kit names it ({@code NULL} for the null tag). */
    public static Object fromKit(String type, Object json) {
        if (json == null || type.equals("NULL")) {
            return null;
        }
        return switch (type) {
            case "STRING" -> (String) json;
            case "INT8" -> ((BigDecimal) json).byteValueExact();
            case "INT16" -> ((BigDecimal) json).shortValueExact();
            case "INT32" -> ((BigDecimal) json).intValueExact();
            case "INT64" -> Long.parseLong((String) json);
            case "FLOAT32" -> Float.parseFloat((String) json);
            case "FLOAT64" -> Double.parseDouble((String) json);
            case "BOOL" -> (Boolean) json;
            case "GUID" -> UUID.fromString((String) json);
            case "DATETIME" -> OffsetDateTime.parse((String) json);
            case "DATEONLY" -> LocalDate.parse((String) json);
            case "TIMEONLY" -> LocalTime.parse((String) json);
            case "BYTES" -> Kit.hex((String) json);
            case "DECIMAL" -> decimal((String) json);
            case "VECTOR" -> {
                List<?> components = (List<?>) json;
                float[] vector = new float[components.size()];
                for (int index = 0; index < vector.length; index++) {
                    vector[index] = Float.parseFloat((String) components.get(index));
                }
                yield vector;
            }
            default -> throw new IllegalArgumentException("No canonical form for " + type);
        };
    }

    private static BigDecimal decimal(String text) {
        BigDecimal value = new BigDecimal(text);
        if (text.startsWith("-") && value.signum() == 0) {
            return Decimals.negativeZero(value.scale());
        }
        return value;
    }

    /** Whether a decoded value is the kit's value of a type. */
    public static boolean same(String type, Object expectedJson, Object actual) {
        Object expected = fromKit(type, expectedJson);
        return sameValue(expected, actual);
    }

    /** Whether two Java values are the same value as the kit compares them, of the same class. */
    public static boolean sameValue(Object expected, Object actual) {
        if (expected == null || actual == null) {
            return expected == null && actual == null;
        }
        if (expected.getClass() != actual.getClass()
                && !(expected instanceof BigDecimal && actual instanceof BigDecimal)) {
            return false;
        }
        return switch (expected) {
            case Float value -> {
                float other = (Float) actual;
                yield Float.isNaN(value)
                        ? Float.isNaN(other)
                        : Float.floatToRawIntBits(value) == Float.floatToRawIntBits(other);
            }
            case Double value -> {
                double other = (Double) actual;
                yield Double.isNaN(value)
                        ? Double.isNaN(other)
                        : Double.doubleToRawLongBits(value) == Double.doubleToRawLongBits(other);
            }
            case BigDecimal value -> {
                BigDecimal other = (BigDecimal) actual;
                yield Decimals.isNegativeZero(value) == Decimals.isNegativeZero(other)
                        && value.scale() == other.scale()
                        && value.unscaledValue().equals(other.unscaledValue());
            }
            case byte[] value -> Arrays.equals(value, (byte[]) actual);
            case float[] value -> {
                float[] other = (float[]) actual;
                if (value.length != other.length) {
                    yield false;
                }
                for (int index = 0; index < value.length; index++) {
                    if (Float.floatToRawIntBits(value[index]) != Float.floatToRawIntBits(other[index])) {
                        yield false;
                    }
                }
                yield true;
            }
            default -> expected.equals(actual);
        };
    }

    /** Whether a decoded value is the kit's canonical value of a column, objects, arrays and pins included. */
    public static boolean matches(Column column, Object expected, Object actual) {
        if (expected == null || actual == null) {
            return expected == null && actual == null;
        }
        if (column.pinned() && column.type() != MqlType.ARRAY) {
            return pinMatches(column.type(), expected, actual);
        }
        return switch (column.type()) {
            case OBJECT -> objectMatches(column, expected, actual);
            case ARRAY -> arrayMatches(column, expected, actual);
            default -> same(column.type().name(), expected, actual);
        };
    }

    @SuppressWarnings("unchecked")
    private static boolean objectMatches(Column column, Object expected, Object actual) {
        if (!(expected instanceof Map<?, ?> wanted) || !(actual instanceof Map<?, ?> got)) {
            return false;
        }
        List<Column> fields = new ArrayList<>(column.fields());
        if (column.polymorphic()) {
            Object discriminator = got.get(column.discriminator());
            for (Subtype subtype : column.subtypes()) {
                if (discriminator instanceof String value && Text.sameName(subtype.value(), value)) {
                    fields.addAll(subtype.fields());
                }
            }
        }
        return fieldsMatch(fields, (Map<String, Object>) wanted, (Map<String, Object>) got);
    }

    private static boolean arrayMatches(Column column, Object expected, Object actual) {
        if (!(expected instanceof List<?> wanted) || !(actual instanceof List<?> got)) {
            return false;
        }
        Column element = Objects.requireNonNull(column.element());
        if (wanted.size() != got.size()) {
            return false;
        }
        for (int index = 0; index < wanted.size(); index++) {
            // No element is NULL, so a null on either side is a difference, never two NULLs that match.
            if (wanted.get(index) == null || got.get(index) == null) {
                return false;
            }
            boolean same = column.pinned()
                    ? pinMatches(element.type(), wanted.get(index), got.get(index))
                    : matches(element, wanted.get(index), got.get(index));
            if (!same) {
                return false;
            }
        }
        return true;
    }

    /** Whether an object's fields are exactly the expected ones, each matching. */
    public static boolean fieldsMatch(List<Column> fields, Map<String, Object> expected, Map<String, Object> actual) {
        if (!expected.keySet().equals(actual.keySet()) || expected.size() != fields.size()) {
            return false;
        }
        for (Column field : fields) {
            if (!matches(field, expected.get(field.name()), actual.get(field.name()))) {
                return false;
            }
        }
        return true;
    }

    @SuppressWarnings("unchecked")
    private static boolean pinMatches(MqlType keyType, Object expected, Object actual) {
        if (!(expected instanceof Map<?, ?> wanted) || !(actual instanceof PinnedReference pin)) {
            return false;
        }
        Map<String, Object> members = (Map<String, Object>) wanted;
        return members.size() == 2
                && same(keyType.name(), members.get("Id"), pin.key())
                && Long.parseLong((String) members.get("Revision")) == pin.revision();
    }

    /** A value for a message. */
    public static String describe(Object value) {
        return switch (value) {
            case null -> "null";
            case byte[] bytes -> "0x" + Kit.hex(bytes);
            case float[] vector -> Arrays.toString(vector);
            case Object[] array -> Arrays.deepToString(array);
            default -> value + " (" + value.getClass().getSimpleName() + ")";
        };
    }
}
