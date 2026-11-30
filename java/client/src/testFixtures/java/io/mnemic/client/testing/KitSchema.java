// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.testing;

import io.mnemic.client.schema.Column;
import io.mnemic.client.schema.Computed;
import io.mnemic.client.schema.PolymorphicMapping;
import io.mnemic.client.schema.Reference;
import io.mnemic.client.schema.ResultSchema;
import io.mnemic.client.schema.Subtype;
import java.math.BigDecimal;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Set;

/**
 * Compares a decoded result schema with a case's {@code expected.schema}: each field's name, type and nullability, and
 * exactly the members the kit lists besides, a member the kit leaves out meaning the field has none of it.
 */
public final class KitSchema {
    private static final Set<String> FIELD_MEMBERS = Set.of(
            "name",
            "type",
            "nullable",
            "primaryKey",
            "dimensions",
            "fields",
            "element",
            "pinned",
            "targetId",
            "targetName",
            "enumId",
            "typeId",
            "computed",
            "discriminator",
            "subtypes");

    private KitSchema() {}

    /**
     * The differences between a decoded schema and the kit's expected one, empty when they match.
     *
     * @param pointer the JSON Pointer of {@code expected} in its case, for binding the values a server chooses
     */
    public static List<String> differences(
            Map<String, Object> expected, ResultSchema actual, String pointer, Varies varies) {
        List<String> differences = new ArrayList<>();
        if (((BigDecimal) expected.get("version")).intValueExact() != actual.version()) {
            differences.add("version " + expected.get("version") + " != " + actual.version());
        }
        fields(Kit.objects(expected, "fields"), actual.columns(), pointer + "/fields", varies, differences);
        PolymorphicMapping mapping = actual.polymorphic();
        if (expected.containsKey("discriminator")) {
            if (mapping == null) {
                differences.add(pointer + ": no polymorphic mapping");
            } else {
                if (!expected.get("discriminator").equals(mapping.discriminator())) {
                    differences.add(pointer + "/discriminator " + mapping.discriminator());
                }
                subtypes(
                        Kit.objects(expected, "subtypes"),
                        mapping.subtypes(),
                        pointer + "/subtypes",
                        varies,
                        differences);
            }
        } else if (mapping != null) {
            differences.add(pointer + ": an unexpected polymorphic mapping");
        }
        readSources(expected, actual.readSources(), pointer + "/readSources", varies, differences);
        return differences;
    }

    /** The read sources a request asked for, their reads and entries, a read's collection identity bound live. */
    @SuppressWarnings("unchecked")
    private static void readSources(
            Map<String, Object> expected,
            io.mnemic.client.schema.@org.jspecify.annotations.Nullable ReadSources actual,
            String pointer,
            Varies varies,
            List<String> differences) {
        if (!expected.containsKey("readSources")) {
            if (actual != null) {
                differences.add(pointer + ": unexpected read sources");
            }
            return;
        }
        if (actual == null) {
            differences.add(pointer + ": no read sources");
            return;
        }
        Map<String, Object> want = Kit.object(expected, "readSources");
        List<Map<String, Object>> reads = Kit.objects(want, "reads");
        if (reads.size() != actual.reads().size()) {
            differences.add(pointer + "/reads: " + actual.reads().size() + " reads where the kit has " + reads.size());
            return;
        }
        for (int index = 0; index < reads.size(); index++) {
            Map<String, Object> read = reads.get(index);
            io.mnemic.client.schema.ReadSources.Read got = actual.reads().get(index);
            String at = pointer + "/reads/" + index;
            check(differences, at + "/mode", read.get("mode"), modeName(got.mode()));
            int collectionId = ((BigDecimal) read.get("collectionId")).intValueExact();
            if (!varies.same(at + "/collectionId", collectionId, got.collectionId())) {
                differences.add(at + "/collectionId: " + got.collectionId() + " where the kit says " + collectionId);
            }
            for (String instant : List.of("at", "from", "to")) {
                Object value = switch (instant) {
                    case "at" -> got.at();
                    case "from" -> got.from();
                    default -> got.to();
                };
                Object kit = read.get(instant);
                check(
                        differences,
                        at + "/" + instant,
                        kit == null ? null : String.valueOf(kit),
                        value == null ? null : String.valueOf(value));
            }
            check(differences, at + "/validFrom", ordinals(read.get("validFrom")), got.validFrom());
            check(differences, at + "/validTo", ordinals(read.get("validTo")), got.validTo());
        }
        List<Map<String, Object>> entries = Kit.objects(want, "entries");
        if (entries.size() != actual.entries().size()) {
            differences.add(
                    pointer + "/entries: " + actual.entries().size() + " entries where the kit has " + entries.size());
            return;
        }
        for (int index = 0; index < entries.size(); index++) {
            Map<String, Object> entry = entries.get(index);
            io.mnemic.client.schema.ReadSources.Entry got = actual.entries().get(index);
            String at = pointer + "/entries/" + index;
            check(differences, at + "/path", ordinals(entry.get("path")), got.path());
            check(
                    differences,
                    at + "/kind",
                    entry.get("kind"),
                    got.kind() == io.mnemic.client.schema.ReadSources.EntryKind.ROW ? "Row" : "Computed");
            check(differences, at + "/reads", ordinals(entry.get("reads")), got.reads());
        }
    }

    private static String modeName(io.mnemic.client.schema.ReadSources.Mode mode) {
        return switch (mode) {
            case CURRENT -> "Current";
            case AS_OF -> "AsOf";
            case RANGE -> "Range";
            case LAST_PER -> "LastPer";
            case PER_ROW -> "PerRow";
            case UNKNOWN -> "Unknown";
        };
    }

    /** A kit path of ordinals as integers; {@code null}, a read without the column, as no ordinals. */
    private static List<Integer> ordinals(Object value) {
        if (value == null) {
            return List.of();
        }
        List<Integer> ordinals = new ArrayList<>();
        for (Object each : (List<?>) value) {
            ordinals.add(((BigDecimal) each).intValueExact());
        }
        return ordinals;
    }

    private static void fields(
            List<Map<String, Object>> expected,
            List<Column> actual,
            String pointer,
            Varies varies,
            List<String> differences) {
        if (expected.size() != actual.size()) {
            differences.add(pointer + ": " + expected.size() + " fields expected, " + actual.size() + " decoded");
            return;
        }
        for (int index = 0; index < expected.size(); index++) {
            field(expected.get(index), actual.get(index), pointer + "/" + index, varies, differences);
        }
    }

    private static void subtypes(
            List<Map<String, Object>> expected,
            List<Subtype> actual,
            String pointer,
            Varies varies,
            List<String> differences) {
        if (expected.size() != actual.size()) {
            differences.add(pointer + ": " + expected.size() + " subtypes expected, " + actual.size() + " decoded");
            return;
        }
        for (int index = 0; index < expected.size(); index++) {
            Map<String, Object> want = expected.get(index);
            Subtype got = actual.get(index);
            if (!want.get("value").equals(got.value())) {
                differences.add(pointer + "/" + index + "/value " + got.value());
            }
            fields(Kit.objects(want, "fields"), got.fields(), pointer + "/" + index + "/fields", varies, differences);
        }
    }

    private static void field(
            Map<String, Object> expected, Column actual, String pointer, Varies varies, List<String> differences) {
        for (String member : expected.keySet()) {
            if (!FIELD_MEMBERS.contains(member)) {
                differences.add(pointer + ": the kit names the member '" + member + "', which this test does not know");
            }
        }
        check(differences, pointer + "/name", expected.get("name"), actual.name());
        check(
                differences,
                pointer + "/type",
                expected.get("type"),
                actual.type().name());
        check(differences, pointer + "/nullable", expected.get("nullable"), actual.nullable());
        check(differences, pointer + "/primaryKey", expected.getOrDefault("primaryKey", false), actual.primaryKey());
        check(differences, pointer + "/pinned", expected.getOrDefault("pinned", false), actual.pinned());
        if (expected.containsKey("dimensions") || actual.dimensions() != 0) {
            check(
                    differences,
                    pointer + "/dimensions",
                    expected.containsKey("dimensions") ? ((BigDecimal) expected.get("dimensions")).intValueExact() : 0,
                    actual.dimensions());
        }
        if (expected.containsKey("fields")) {
            fields(Kit.objects(expected, "fields"), actual.fields(), pointer + "/fields", varies, differences);
        } else if (!actual.fields().isEmpty()) {
            differences.add(pointer + ": unexpected nested fields");
        }
        Column element = actual.element();
        if (expected.containsKey("element")) {
            if (element == null) {
                differences.add(pointer + ": no element field");
            } else {
                field(Kit.object(expected, "element"), element, pointer + "/element", varies, differences);
            }
        } else if (element != null) {
            differences.add(pointer + ": an unexpected element field");
        }
        Reference reference = actual.reference();
        Object targetId =
                expected.containsKey("targetId") ? ((BigDecimal) expected.get("targetId")).intValueExact() : null;
        Object actualTarget = reference != null && reference.pendingTarget() == null ? reference.targetId() : null;
        if (targetId == null ? actualTarget != null : !varies.same(pointer + "/targetId", targetId, actualTarget)) {
            differences.add(pointer + "/targetId " + actualTarget + " where the kit says " + targetId);
        }
        check(
                differences,
                pointer + "/targetName",
                expected.get("targetName"),
                reference != null ? reference.pendingTarget() : null);
        // An enum's and a named type's identities are minted at random, which a live run binds.
        identity(
                differences,
                pointer + "/enumId",
                expected.get("enumId"),
                Objects.toString(actual.enumId(), null),
                varies);
        identity(
                differences,
                pointer + "/typeId",
                expected.get("typeId"),
                Objects.toString(actual.typeId(), null),
                varies);
        Computed computed = actual.computed();
        check(
                differences,
                pointer + "/computed",
                expected.get("computed"),
                computed == null ? null : computed.stored() ? "stored" : "virtual");
        check(differences, pointer + "/discriminator", expected.get("discriminator"), actual.discriminator());
        if (expected.containsKey("subtypes")) {
            subtypes(Kit.objects(expected, "subtypes"), actual.subtypes(), pointer + "/subtypes", varies, differences);
        } else if (!actual.subtypes().isEmpty()) {
            differences.add(pointer + ": unexpected subtypes");
        }
    }

    private static void identity(
            List<String> differences, String pointer, Object expected, Object actual, Varies varies) {
        boolean same = (expected == null || actual == null)
                ? Objects.equals(expected, actual)
                : varies.same(pointer, expected, actual);
        if (!same) {
            differences.add(pointer + ": " + actual + " where the kit says " + expected);
        }
    }

    private static void check(List<String> differences, String pointer, Object expected, Object actual) {
        if (!Objects.equals(expected, actual)) {
            differences.add(pointer + ": " + actual + " where the kit says " + expected);
        }
    }
}
