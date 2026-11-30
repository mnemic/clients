// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import io.mnemic.client.MqlType;
import io.mnemic.client.schema.Column;
import io.mnemic.client.schema.Computed;
import io.mnemic.client.schema.ObjectCheck;
import io.mnemic.client.schema.PolymorphicMapping;
import io.mnemic.client.schema.ReadSources;
import io.mnemic.client.schema.Reference;
import io.mnemic.client.schema.ReferenceBinding;
import io.mnemic.client.schema.ResultSchema;
import io.mnemic.client.schema.Subtype;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.UUID;
import org.jspecify.annotations.Nullable;

/**
 * Decodes a result schema payload and refuses every payload the result-schema page calls malformed, so a schema it
 * returns lays out rows exactly as the server wrote them.
 */
public final class SchemaDecoder {
    private static final int MAX_FIELDS = 1028;
    private static final int MAX_DEPTH = 32;
    private static final int MAX_SUBTYPES = 1024;
    private static final int MAX_CHECKS = 256;
    private static final int MAX_BINDINGS = 4096;
    private static final int MAX_BINDING_PATH = 4096;
    private static final int MAX_BINDING_MEMBER = 1024;
    private static final int MAX_PATH_DEPTH = 33;
    private static final int MAX_ORDINAL = 1027;

    private static final int POLYMORPHIC = 0x0001;
    private static final int RESERVED = 0x0002;
    private static final int READ_SOURCES = 0x0004;
    private static final int EXTENDED_FLAGS = 0x0008;
    private static final int DEFINED = 0x000F;

    /** The reference-binding kinds by their wire byte, from 1. */
    private static final List<ReferenceBinding.Kind> BINDING_KINDS = List.of(
            ReferenceBinding.Kind.COLLECTION,
            ReferenceBinding.Kind.ENUM,
            ReferenceBinding.Kind.NAMED_TYPE,
            ReferenceBinding.Kind.VIEW,
            ReferenceBinding.Kind.MATERIALIZED_VIEW,
            ReferenceBinding.Kind.ENUM_MEMBER);

    /** The read modes by their wire byte, from 0. */
    private static final List<ReadSources.Mode> READ_MODES = List.of(
            ReadSources.Mode.CURRENT,
            ReadSources.Mode.AS_OF,
            ReadSources.Mode.RANGE,
            ReadSources.Mode.LAST_PER,
            ReadSources.Mode.PER_ROW,
            ReadSources.Mode.UNKNOWN);

    private static final Set<String> REMOVE_ACTIONS = Set.of("", "Restrict", "Cascade", "SetNull");
    private static final String WHAT = "A result schema";

    private final WireReader reader;
    private boolean extended;
    private boolean markerSeen;

    private SchemaDecoder(byte[] data, int start) {
        this.reader = new WireReader(data, start, data.length, WHAT);
    }

    /**
     * Decodes the payload from {@code start} to the end of {@code data}.
     *
     * @throws Malformed for a payload the result-schema page calls malformed
     */
    public static ResultSchema decode(byte[] data, int start) {
        return new SchemaDecoder(data, start).parse();
    }

    private static Malformed malformed(String message) {
        return Malformed.body(message);
    }

    private ResultSchema parse() {
        if (reader.u8("the magic") != 0xFF) {
            throw malformed("A result schema does not begin with the magic byte FF.");
        }
        if (reader.u8("the format version") != 1) {
            throw malformed("A result schema is not of format version 1.");
        }
        int version = reader.i32("the schema version");
        if (version < 0) {
            throw malformed("A result schema has the negative schema version " + version + ".");
        }
        int flags = reader.u16("the collection flags");
        if ((flags & ~DEFINED) != 0 || (flags & RESERVED) != 0) {
            throw malformed("A result schema sets undefined collection flags 0x%04x.".formatted(flags));
        }
        extended = (flags & EXTENDED_FLAGS) != 0;
        String mappingDiscriminator = null;
        List<Subtype> mappingSubtypes = List.of();
        if ((flags & POLYMORPHIC) != 0) {
            mappingDiscriminator = reader.textI16("the polymorphic mapping's discriminator");
            if (Text.isBlank(mappingDiscriminator)) {
                throw malformed("A polymorphic mapping's discriminator name is blank.");
            }
            mappingSubtypes = subtypes(0, true, "The polymorphic mapping");
        }
        List<Column> fields = fields(0);
        PolymorphicMapping mapping = null;
        if (mappingDiscriminator != null) {
            checkDiscriminator(fields, mappingDiscriminator, "The polymorphic mapping");
            checkExtensions(fields, mappingSubtypes, "The polymorphic mapping");
            boolean envelope = false;
            for (Column field : fields) {
                envelope |= isEnvelope(field);
            }
            if (!envelope) {
                throw malformed("A polymorphic mapping comes without the engine-managed BYTES column Envelope.");
            }
            mapping = new PolymorphicMapping(mappingDiscriminator, mappingSubtypes);
        }
        ReadSources readSources = (flags & READ_SOURCES) != 0 ? readSources(fields) : null;
        reader.finish();
        if (extended && !markerSeen) {
            throw malformed("A result schema sets the extended-flags bit while no field sets the CreatedBy marker.");
        }
        return new ResultSchema(version, flags, fields, mapping, readSources);
    }

    /** Whether a top-level field is a polymorphic collection's row envelope, the engine-managed BYTES Envelope. */
    public static boolean isEnvelope(Column field) {
        return field.name().equals("Envelope") && field.engineManaged() && field.type() == MqlType.BYTES;
    }

    private int count(String field, int low, int high) {
        int count = reader.i16(field);
        if (count < low || count > high) {
            throw malformed("A result schema's " + field + " is " + count + ", outside " + low + " to " + high + ".");
        }
        return count;
    }

    private List<Column> fields(int depth) {
        int count = count("field count", 0, MAX_FIELDS);
        List<Column> fields = new ArrayList<>(count);
        Set<String> names = new HashSet<>();
        for (int index = 0; index < count; index++) {
            Column field = field(depth);
            if (!names.add(Text.foldCase(field.name()))) {
                throw malformed(
                        "A result schema repeats the field name '" + field.name() + "' without regard to case.");
            }
            fields.add(field);
        }
        return fields;
    }

    private List<Subtype> subtypes(int depth, boolean withVersion, String owner) {
        int count = count("subtype count", 1, MAX_SUBTYPES);
        List<Subtype> subtypes = new ArrayList<>(count);
        Set<String> values = new HashSet<>();
        for (int index = 0; index < count; index++) {
            String value = reader.textI16("a discriminator value");
            if (Text.isBlank(value)) {
                throw malformed(owner + " has a blank discriminator value.");
            }
            Integer extensionVersion = null;
            if (withVersion) {
                extensionVersion = reader.i32("an extension version");
                if (extensionVersion < 0) {
                    throw malformed(owner + " has the negative extension version " + extensionVersion + ".");
                }
            }
            List<Column> fields = fields(depth);
            if (!values.add(Text.foldCase(value))) {
                throw malformed(owner + " repeats the discriminator value '" + value + "' without regard to case.");
            }
            subtypes.add(new Subtype(value, fields, extensionVersion));
        }
        return subtypes;
    }

    private List<ReferenceBinding> bindings() {
        int length = reader.i32("the reference bindings' length");
        if (length < 5 || length > reader.remaining()) {
            throw malformed("A result schema's reference bindings have the length " + length + ".");
        }
        int end = reader.position() + length;
        if (reader.u8("the reference bindings' format") != 1) {
            throw malformed("A result schema's reference bindings are not of format 1.");
        }
        int count = reader.i32("the reference binding count");
        if (count < 0 || count > MAX_BINDINGS) {
            throw malformed("A result schema has " + count + " reference bindings, outside 0 to 4,096.");
        }
        List<ReferenceBinding> bindings = new ArrayList<>(Math.min(count, 64));
        Set<String> paths = new HashSet<>();
        for (int index = 0; index < count; index++) {
            int pathLength = reader.i32("a binding path's length");
            if (pathLength < 1 || pathLength > MAX_BINDING_PATH) {
                throw malformed("A binding path is " + pathLength + " bytes, outside 1 to 4,096.");
            }
            String path = reader.text(pathLength, "a binding path");
            if (!path.startsWith("$")) {
                throw malformed("The binding path '" + path + "' does not start with $.");
            }
            if (!paths.add(path)) {
                throw malformed("A reference-binding set repeats the path '" + path + "'.");
            }
            int kindByte = reader.u8("a binding kind");
            if (kindByte < 1 || kindByte > 6) {
                throw malformed(kindByte + " is no reference-binding kind.");
            }
            ReferenceBinding.Kind kind = BINDING_KINDS.get(kindByte - 1);
            int collectionId = reader.i32("a binding's collection identity");
            UUID definitionId = reader.guid("a binding's definition identity");
            boolean noDefinition =
                    definitionId.getMostSignificantBits() == 0 && definitionId.getLeastSignificantBits() == 0;
            if (kind == ReferenceBinding.Kind.COLLECTION) {
                if (collectionId <= 0 || !noDefinition) {
                    throw malformed("A collection binding needs a positive collection identity and no definition.");
                }
            } else if (collectionId != 0 || noDefinition) {
                throw malformed("A binding other than a collection needs a definition identity and no collection.");
            }
            String member = null;
            if (kind == ReferenceBinding.Kind.ENUM_MEMBER) {
                int memberLength = reader.i32("an enum member's length");
                if (memberLength < 1 || memberLength > MAX_BINDING_MEMBER) {
                    throw malformed("An enum member binding is " + memberLength + " bytes, outside 1 to 1,024.");
                }
                member = reader.text(memberLength, "an enum member");
            }
            bindings.add(new ReferenceBinding(path, kind, collectionId, definitionId, member));
        }
        if (reader.position() != end) {
            throw malformed("A result schema's reference bindings do not fill their length exactly.");
        }
        return bindings;
    }

    private Column field(int depth) {
        if (depth > MAX_DEPTH) {
            throw malformed("A result schema nests deeper than depth 32.");
        }
        int typeByte = reader.u8("a field type");
        MqlType type = MqlType.ofSchemaByte(typeByte);
        if (type == null) {
            throw malformed("0x%02x is no field type.".formatted(typeByte));
        }
        int flags = reader.u16("a field's flags");
        boolean createdBy = false;
        if (extended) {
            int extendedFlags = reader.u8("a field's extended flags");
            if ((extendedFlags & 0xFE) != 0) {
                throw malformed("A field sets undefined extended flags 0x%02x.".formatted(extendedFlags));
            }
            createdBy = (extendedFlags & 1) != 0;
            markerSeen |= createdBy;
        }
        String name = reader.textI16("a field name");
        // A field path reads '.' as its separator and '[' and ']' as its element markers, so no field name holds them.
        if (Text.isBlank(name) || name.indexOf('.') >= 0 || name.indexOf('[') >= 0 || name.indexOf(']') >= 0) {
            throw malformed("'" + name + "' is no field name.");
        }

        int dimensions = 0;
        List<Column> nested = List.of();
        Column element = null;
        switch (type) {
            case VECTOR -> {
                dimensions = reader.i32("a VECTOR's dimensions");
                if (dimensions < 1 || dimensions > Values.MAX_DIMENSIONS) {
                    throw malformed("A VECTOR has " + dimensions + " dimensions, outside 1 to 32,768.");
                }
            }
            case OBJECT -> nested = fields(depth + 1);
            case ARRAY -> {
                element = field(depth + 1);
                // No element is ever NULL, so no element field is nullable, at any depth and in any shape: each
                // element field is checked here as it is read, an inner array's and an object element's own included.
                if (element.nullable()) {
                    throw malformed("The element of the ARRAY '" + name
                            + "' sets the nullable flag, which no array's element sets.");
                }
                // An array of pins sets the flag on the ARRAY whose elements are the pins: the inner ARRAY of an array
                // of arrays of pins, and never the pins' own key type.
                if (element.pinned() && element.type() != MqlType.ARRAY) {
                    throw malformed("The element of the ARRAY '" + name
                            + "' sets the pinned flag, which only an ARRAY of pins sets.");
                }
            }
            default -> {}
        }

        Reference reference = null;
        if ((flags & Column.REFERENCE) != 0) {
            int targetId = reader.i32("a reference's target");
            if (targetId < 0) {
                throw malformed("A reference has the negative target identity " + targetId + ".");
            }
            String pending = null;
            if (targetId == 0) {
                pending = reader.textI16("a pending reference's target");
                if (Text.isBlank(pending)) {
                    throw malformed("A pending reference names a blank target.");
                }
            }
            String action = reader.textI16("a reference's remove action");
            if (!REMOVE_ACTIONS.contains(action)) {
                throw malformed("'" + action + "' is no remove action.");
            }
            reference = new Reference(targetId, pending, action);
        }
        UUID enumId = (flags & Column.ENUM) != 0 ? reader.nonzeroGuid("an enum identity") : null;
        UUID typeId = (flags & Column.NAMED_TYPE) != 0 ? reader.nonzeroGuid("a named-type identity") : null;
        String discriminator = (flags & Column.DISCRIMINATOR) != 0 ? reader.textI16("a discriminator") : null;
        List<Subtype> subtypes =
                (flags & Column.SUBTYPES) != 0 ? subtypes(depth + 1, false, "The field '" + name + "'") : List.of();
        String defaultText = null;
        if ((flags & Column.DEFAULT) != 0) {
            defaultText = reader.textI16("a default");
            if (Text.isBlank(defaultText)) {
                throw malformed("The field '" + name + "' has a blank default.");
            }
        }
        Computed computed = null;
        if ((flags & Column.COMPUTED) != 0) {
            String expression = reader.textI16("a computed expression");
            if (Text.isBlank(expression)) {
                throw malformed("The field '" + name + "' has a blank computed expression.");
            }
            int storage = reader.u8("a computed column's storage");
            if (storage > 1) {
                throw malformed(storage + " is no computed-column storage.");
            }
            computed = new Computed(expression, storage == 1, bindings());
        }
        List<ObjectCheck> checks = List.of();
        if ((flags & Column.OBJECT_CHECKS) != 0) {
            int count = count("object check count", 1, MAX_CHECKS);
            List<ObjectCheck> parsed = new ArrayList<>(count);
            for (int index = 0; index < count; index++) {
                String checkName = reader.textI16("a check's name");
                String checkExpression = reader.textI16("a check's expression");
                if (Text.isBlank(checkExpression)) {
                    throw malformed("The field '" + name + "' has a check with a blank expression.");
                }
                parsed.add(new ObjectCheck(checkName, checkExpression, bindings()));
            }
            checks = parsed;
        }

        Column field = new Column(
                name,
                type,
                flags,
                createdBy,
                dimensions,
                nested,
                element,
                reference,
                enumId,
                typeId,
                discriminator,
                subtypes,
                defaultText,
                computed,
                checks);
        validate(field);
        return field;
    }

    private static void validate(Column field) {
        int flags = field.flags();
        String name = field.name();
        MqlType type = field.type();
        if ((flags & Column.PRIMARY_KEY) != 0
                && ((flags
                                        & (Column.NULLABLE
                                                | Column.COMPUTED
                                                | Column.ENGINE_MANAGED
                                                | Column.PINNED
                                                | Column.DEFAULT))
                                != 0
                        || !type.isKeyType())) {
            throw malformed("The primary key '" + name
                    + "' is nullable, computed, engine-managed, pinned, defaulted or no key type.");
        }
        if ((flags & Column.AUTO_INCREMENT) != 0
                && ((flags & Column.PRIMARY_KEY) == 0 || (type != MqlType.INT32 && type != MqlType.INT64))) {
            throw malformed("Auto-increment is on '" + name + "', which is no INT32 or INT64 primary key.");
        }
        if ((flags & Column.SEQUENTIAL) != 0 && ((flags & Column.PRIMARY_KEY) == 0 || type != MqlType.GUID)) {
            throw malformed("Sequential is on '" + name + "', which is no GUID primary key.");
        }
        if ((flags & Column.AUTO_INCREMENT) != 0 && (flags & Column.SEQUENTIAL) != 0) {
            throw malformed("The field '" + name + "' is both auto-increment and sequential.");
        }
        if ((flags & Column.COMPUTED) != 0 && (flags & (Column.DEFAULT | Column.PINNED | Column.REFERENCE)) != 0) {
            throw malformed("The computed field '" + name + "' declares a default, a pin or a reference.");
        }
        if ((flags & Column.PINNED) != 0 && (flags & Column.DEFAULT) != 0) {
            throw malformed("The pinned field '" + name + "' declares a default.");
        }
        Reference reference = field.reference();
        if (reference != null) {
            if ((flags & Column.PINNED) != 0 && reference.removeAction().equals("Cascade")) {
                throw malformed("The pinned reference '" + name + "' uses the remove action Cascade.");
            }
            if (reference.removeAction().equals("SetNull") && (flags & Column.NULLABLE) == 0) {
                throw malformed("SetNull is on '" + name + "', which is not nullable.");
            }
        }
        if ((flags & Column.MATCH_FULL) != 0 && (flags & Column.REFERENCE) == 0) {
            throw malformed("Match full is set without a reference on '" + name + "'.");
        }
        Column element = field.element();
        if ((flags & (Column.PINNED | Column.REFERENCE)) != 0) {
            MqlType keyType = element != null ? element.type() : type;
            if (!keyType.isKeyType()) {
                throw malformed("The pinned or reference field '" + name + "' has no key type.");
            }
        }
        if ((flags & Column.ENUM) != 0 && (!isEnumType(type) || (flags & Column.NAMED_TYPE) != 0)) {
            throw malformed(
                    "An enum identity is on '" + name + "', which is no integer or GUID, or also has a named type.");
        }
        if ((flags & Column.NAMED_TYPE) != 0 && type != MqlType.OBJECT) {
            throw malformed("A named-type identity is on '" + name + "', which is no OBJECT.");
        }
        if ((flags & Column.OBJECT_CHECKS) != 0 && type != MqlType.OBJECT) {
            throw malformed("Object checks are on '" + name + "', which is no OBJECT.");
        }
        if (field.createdBy()
                && (type != MqlType.BYTES || (flags & (Column.PINNED | Column.REFERENCE | Column.COMPUTED)) != 0)) {
            throw malformed("The CreatedBy marker is on '" + name + "', which is no plain BYTES field.");
        }

        int polymorphism = flags & (Column.POLYMORPHIC | Column.DISCRIMINATOR | Column.SUBTYPES);
        if (type != MqlType.OBJECT && type != MqlType.ARRAY) {
            if (polymorphism != 0) {
                throw malformed("The " + type + " field '" + name + "' carries a polymorphic mapping.");
            }
            return;
        }
        if ((flags & Column.POLYMORPHIC) == 0) {
            if (polymorphism != 0) {
                throw malformed(
                        "The field '" + name + "' carries a discriminator or subtypes without the polymorphic flag.");
            }
            if (element != null && element.type() == MqlType.OBJECT && element.polymorphic()) {
                throw malformed("The ARRAY '" + name + "' holds polymorphic elements without the polymorphic flag.");
            }
            return;
        }
        String owner = "The field '" + name + "'";
        if (type == MqlType.OBJECT) {
            String discriminator = field.discriminator();
            if (discriminator == null || field.subtypes().isEmpty()) {
                throw malformed("The polymorphic OBJECT '" + name + "' lacks a discriminator or subtypes.");
            }
            checkDiscriminator(field.fields(), discriminator, owner);
            checkExtensions(field.fields(), field.subtypes(), owner);
            return;
        }
        if (element == null || element.type() != MqlType.OBJECT || !element.polymorphic()) {
            throw malformed("The polymorphic ARRAY '" + name + "' does not hold polymorphic OBJECT elements.");
        }
        if ((flags & Column.SUBTYPES) != 0 && (flags & Column.DISCRIMINATOR) == 0) {
            throw malformed("The polymorphic ARRAY '" + name + "' repeats subtypes without a discriminator.");
        }
        String discriminator = field.discriminator();
        if (discriminator != null && !discriminator.equals(element.discriminator())) {
            throw malformed(
                    "The polymorphic ARRAY '" + name + "' repeats a discriminator that differs from its element's.");
        }
        if (!field.subtypes().isEmpty() && !field.subtypes().equals(element.subtypes())) {
            throw malformed("The polymorphic ARRAY '" + name + "' repeats subtypes that differ from its element's.");
        }
    }

    private static boolean isEnumType(MqlType type) {
        return switch (type) {
            case INT8, INT16, INT32, INT64, GUID -> true;
            default -> false;
        };
    }

    private static @Nullable Column find(List<Column> fields, String name) {
        String folded = Text.foldCase(name);
        for (Column field : fields) {
            if (Text.foldCase(field.name()).equals(folded)) {
                return field;
            }
        }
        return null;
    }

    private static void checkDiscriminator(List<Column> fields, String name, String owner) {
        Column target = find(fields, name);
        if (target == null
                || target.type() != MqlType.STRING
                || (target.flags() & (Column.COMPUTED | Column.ENGINE_MANAGED | Column.DEFAULT)) != 0) {
            throw malformed(owner + " names the discriminator '" + name + "', which is no plain STRING field.");
        }
    }

    private static void checkExtensions(List<Column> fields, List<Subtype> subtypes, String owner) {
        Set<String> base = new HashSet<>();
        for (Column field : fields) {
            base.add(Text.foldCase(field.name()));
        }
        for (Subtype subtype : subtypes) {
            for (Column extension : subtype.fields()) {
                if (base.contains(Text.foldCase(extension.name()))) {
                    throw malformed(owner + " has a subtype '" + subtype.value() + "' that repeats the base field '"
                            + extension.name() + "'.");
                }
            }
        }
    }

    // Read sources

    private static Column resolve(List<Integer> path, List<Column> fields) {
        List<Column> level = fields;
        Column target = null;
        for (int index = 0; index < path.size(); index++) {
            int ordinal = path.get(index);
            if (ordinal >= level.size()) {
                throw malformed("A read-source path names ordinal " + ordinal + ", which its level does not have.");
            }
            target = level.get(ordinal);
            if (index + 1 < path.size()) {
                if (target.type() != MqlType.OBJECT) {
                    throw malformed("A read-source path passes through a field that is no OBJECT.");
                }
                level = target.fields();
            }
        }
        if (target == null) {
            throw malformed("A read-source path is empty.");
        }
        return target;
    }

    private List<Integer> path(String what) {
        int depth = reader.u8(what + "'s depth");
        if (depth > MAX_PATH_DEPTH) {
            throw malformed("A read-source path is " + depth + " ordinals deep, above 33.");
        }
        List<Integer> ordinals = new ArrayList<>(depth);
        for (int index = 0; index < depth; index++) {
            int ordinal = reader.u16(what + "'s ordinal");
            if (ordinal > MAX_ORDINAL) {
                throw malformed("A read-source path ordinal is above 1,027.");
            }
            ordinals.add(ordinal);
        }
        return ordinals;
    }

    private long ticks(String what) {
        long value = reader.i64(what);
        if (value < 0 || value > Values.MAX_TICKS) {
            throw malformed("A read source's " + what + " " + value + " is outside the DATETIME range.");
        }
        return value;
    }

    private List<Integer> versionPath(List<Column> fields, String what) {
        List<Integer> path = path(what);
        if (!path.isEmpty() && resolve(path, fields).type() != MqlType.DATETIME) {
            throw malformed("A read's " + what + " path does not end at a DATETIME field.");
        }
        return path;
    }

    private static int compare(List<Integer> left, List<Integer> right) {
        int shared = Math.min(left.size(), right.size());
        for (int index = 0; index < shared; index++) {
            int order = Integer.compare(left.get(index), right.get(index));
            if (order != 0) {
                return order;
            }
        }
        return Integer.compare(left.size(), right.size());
    }

    private ReadSources readSources(List<Column> fields) {
        int readCount = reader.u16("the read count");
        List<ReadSources.Read> reads = new ArrayList<>(readCount);
        for (int index = 0; index < readCount; index++) {
            int modeByte = reader.u8("a read's mode");
            if (modeByte >= READ_MODES.size()) {
                throw malformed(modeByte + " is no read mode.");
            }
            ReadSources.Mode mode = READ_MODES.get(modeByte);
            int collectionId = reader.i32("a read's collection");
            if (collectionId < 0) {
                throw malformed("A read names the negative collection " + collectionId + ".");
            }
            Long at = null;
            Long from = null;
            Long to = null;
            if (mode == ReadSources.Mode.AS_OF) {
                at = ticks("instant");
            } else if (mode == ReadSources.Mode.RANGE || mode == ReadSources.Mode.LAST_PER) {
                from = ticks("start");
                to = ticks("end");
                if (from >= to) {
                    throw malformed("A read's range does not start before it ends.");
                }
            }
            List<Integer> validFrom = versionPath(fields, "ValidFrom");
            List<Integer> validTo = versionPath(fields, "ValidTo");
            ReadSources.Read read = new ReadSources.Read(mode, collectionId, at, from, to, validFrom, validTo);
            if (reads.contains(read)) {
                throw malformed("Two reads of a read-source section hold the same values.");
            }
            reads.add(read);
        }
        int entryCount = reader.u16("the entry count");
        List<ReadSources.Entry> entries = new ArrayList<>(entryCount);
        int nextRead = 0;
        List<Integer> previous = null;
        for (int index = 0; index < entryCount; index++) {
            List<Integer> path = path("an entry path");
            if (path.isEmpty()) {
                throw malformed("A read-source entry has an empty path.");
            }
            resolve(path, fields);
            if (previous != null
                    && (compare(path, previous) <= 0
                            || (path.size() >= previous.size()
                                    && path.subList(0, previous.size()).equals(previous)))) {
                throw malformed("Read-source entries are not in strictly ascending order of paths that do not nest.");
            }
            previous = path;
            int kindByte = reader.u8("an entry kind");
            if (kindByte > 1) {
                throw malformed(kindByte + " is no read-source entry kind.");
            }
            ReadSources.EntryKind kind = kindByte == 0 ? ReadSources.EntryKind.ROW : ReadSources.EntryKind.COMPUTED;
            List<Integer> indices = new ArrayList<>();
            if (kind == ReadSources.EntryKind.ROW) {
                indices.add(reader.u16("an entry's read"));
            } else {
                int count = reader.u16("an entry's read count");
                if (count < 1) {
                    throw malformed("A computed read-source entry names no read.");
                }
                for (int read = 0; read < count; read++) {
                    int value = reader.u16("an entry's read");
                    if (!indices.isEmpty() && value <= indices.get(indices.size() - 1)) {
                        throw malformed("A computed read-source entry's reads are not in strictly ascending order.");
                    }
                    indices.add(value);
                }
            }
            for (int read : indices) {
                if (read >= reads.size()) {
                    throw malformed("A read-source entry names read " + read + " of " + reads.size() + ".");
                }
                if (read == nextRead) {
                    nextRead++;
                } else if (read > nextRead) {
                    throw malformed("Reads are not numbered in the order the entries first name them.");
                }
            }
            entries.add(new ReadSources.Entry(path, kind, indices));
        }
        if (nextRead != reads.size()) {
            throw malformed("A read of a read-source section is named by no entry.");
        }
        return new ReadSources(reads, entries);
    }
}
