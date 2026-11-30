// SPDX-License-Identifier: Apache-2.0

//! The result schema: the description of a result's columns that comes before its rows (`result-schema.md`).

use std::cmp::Ordering;
use std::collections::HashSet;
use std::fmt;

use crate::error::ProtocolError;
use crate::params::MAX_VECTOR_DIMENSIONS;
use crate::reader::{Reader, Result};
use crate::text::{fold_case, is_blank};
use crate::values::{MAX_TICKS, Uuid};

/// An MQL type, by its byte in a result schema (`result-schema.md#type-bytes`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum Type {
    /// `BOOL`.
    Bool = 0x00,
    /// `INT32`.
    Int32 = 0x01,
    /// `INT64`.
    Int64 = 0x02,
    /// `FLOAT64`.
    Float64 = 0x03,
    /// `DECIMAL`.
    Decimal = 0x04,
    /// `GUID`.
    Guid = 0x05,
    /// `DATETIME`.
    DateTime = 0x06,
    /// `DATEONLY`.
    DateOnly = 0x07,
    /// `TIMEONLY`.
    TimeOnly = 0x08,
    /// `INT8`.
    Int8 = 0x09,
    /// `INT16`.
    Int16 = 0x0A,
    /// `FLOAT32`.
    Float32 = 0x0B,
    /// `STRING`.
    String = 0x0C,
    /// `BYTES`.
    Bytes = 0x0D,
    /// `OBJECT`.
    Object = 0x0E,
    /// `ARRAY`.
    Array = 0x0F,
    /// `VECTOR`.
    Vector = 0x10,
}

const TYPES: [Type; 17] = [
    Type::Bool,
    Type::Int32,
    Type::Int64,
    Type::Float64,
    Type::Decimal,
    Type::Guid,
    Type::DateTime,
    Type::DateOnly,
    Type::TimeOnly,
    Type::Int8,
    Type::Int16,
    Type::Float32,
    Type::String,
    Type::Bytes,
    Type::Object,
    Type::Array,
    Type::Vector,
];

impl Type {
    /// The type a byte names, or `None` for a byte above `0x10`.
    #[must_use]
    pub fn from_byte(byte: u8) -> Option<Self> {
        TYPES.get(usize::from(byte)).copied()
    }

    /// The type an MQL type name names, such as `INT64`.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        TYPES.into_iter().find(|t| t.name() == name)
    }

    /// The type's byte.
    #[must_use]
    pub const fn as_byte(self) -> u8 {
        self as u8
    }

    /// The type's MQL name, such as `DATETIME`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Bool => "BOOL",
            Self::Int32 => "INT32",
            Self::Int64 => "INT64",
            Self::Float64 => "FLOAT64",
            Self::Decimal => "DECIMAL",
            Self::Guid => "GUID",
            Self::DateTime => "DATETIME",
            Self::DateOnly => "DATEONLY",
            Self::TimeOnly => "TIMEONLY",
            Self::Int8 => "INT8",
            Self::Int16 => "INT16",
            Self::Float32 => "FLOAT32",
            Self::String => "STRING",
            Self::Bytes => "BYTES",
            Self::Object => "OBJECT",
            Self::Array => "ARRAY",
            Self::Vector => "VECTOR",
        }
    }

    /// The bytes a value of a fixed-width type takes in a row; `None` for a type of the variable-width region.
    #[must_use]
    pub const fn width(self) -> Option<usize> {
        Some(match self {
            Self::Bool | Self::Int8 => 1,
            Self::Int16 => 2,
            Self::Int32 | Self::Float32 | Self::DateOnly => 4,
            Self::Int64 | Self::Float64 | Self::TimeOnly => 8,
            Self::DateTime => 10,
            Self::Decimal | Self::Guid => 16,
            Self::String | Self::Bytes | Self::Object | Self::Array | Self::Vector => return None,
        })
    }

    /// Whether a primary key, a reference or a pin may be of this type.
    #[must_use]
    pub const fn is_key_type(self) -> bool {
        matches!(self, Self::Int8 | Self::Int16 | Self::Int32 | Self::Int64 | Self::Guid | Self::String | Self::Bytes)
    }

    const fn is_enum_type(self) -> bool {
        matches!(self, Self::Int8 | Self::Int16 | Self::Int32 | Self::Int64 | Self::Guid)
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A field's flags word (`result-schema.md#field-flags`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct FieldFlags(u16);

impl FieldFlags {
    /// The field may be NULL.
    pub const NULLABLE: Self = Self(0x0001);
    /// The field is the primary key.
    pub const PRIMARY_KEY: Self = Self(0x0002);
    /// An `OBJECT` value, or an `ARRAY`'s elements, are polymorphic envelopes.
    pub const POLYMORPHIC: Self = Self(0x0004);
    /// The field declares a foreign key.
    pub const REFERENCE: Self = Self(0x0008);
    /// The discriminator section follows.
    pub const DISCRIMINATOR: Self = Self(0x0010);
    /// The subtypes section follows.
    pub const SUBTYPES: Self = Self(0x0020);
    /// The values are members of an enum.
    pub const ENUM: Self = Self(0x0040);
    /// The key is assigned by a counter.
    pub const AUTO_INCREMENT: Self = Self(0x0080);
    /// The engine filled the field.
    pub const ENGINE_MANAGED: Self = Self(0x0100);
    /// Each value is a pinned reference.
    pub const PINNED: Self = Self(0x0200);
    /// The field declares a default.
    pub const DEFAULT: Self = Self(0x0400);
    /// The field is a computed column.
    pub const COMPUTED: Self = Self(0x0800);
    /// The key is a generated version 7 UUID.
    pub const SEQUENTIAL: Self = Self(0x1000);
    /// The reference uses `MATCH FULL`.
    pub const MATCH_FULL: Self = Self(0x2000);
    /// The shape comes from a named composite type.
    pub const NAMED_TYPE: Self = Self(0x4000);
    /// The object carries `CHECK` constraints from its named type.
    pub const OBJECT_CHECKS: Self = Self(0x8000);

    /// The flags of a word.
    #[must_use]
    pub const fn from_bits(bits: u16) -> Self {
        Self(bits)
    }

    /// The word.
    #[must_use]
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// Whether every flag of `other` is set.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether any flag of `other` is set.
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
}

impl std::ops::BitOr for FieldFlags {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// A foreign key: the target collection's identity, or a pending target's name, and the remove action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    /// The target's `CollectionId`, or 0 for a pending reference.
    pub target_id: i32,
    /// A pending reference's target name.
    pub pending_target: Option<String>,
    /// `""` (the default action), `Restrict`, `Cascade` or `SetNull`.
    pub remove_action: String,
}

/// What a name inside a computed expression or a check refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingKind {
    /// A collection.
    Collection,
    /// An enum.
    Enum,
    /// A named type.
    NamedType,
    /// A view.
    View,
    /// A materialized view.
    MaterializedView,
    /// An enum member.
    EnumMember,
}

/// Which catalog object a name at `path` inside an expression refers to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReferenceBinding {
    /// The place in the expression, starting with `$`.
    pub path: String,
    /// What the name refers to.
    pub kind: BindingKind,
    /// A collection's identity, 0 for every other kind.
    pub collection_id: i32,
    /// The definition's identity, all zeros for a collection.
    pub definition_id: Uuid,
    /// An enum member's canonical value.
    pub member: Option<String>,
}

/// A computed column's expression, whether it is stored, and its reference bindings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Computed {
    /// The expression as MQL text.
    pub expression: String,
    /// Whether the column is stored rather than virtual.
    pub stored: bool,
    /// The expression's reference bindings.
    pub bindings: Vec<ReferenceBinding>,
}

/// A `CHECK` an `OBJECT` carries from its named type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectCheck {
    /// The check's name; empty for an anonymous check.
    pub name: String,
    /// The expression as MQL text.
    pub expression: String,
    /// The expression's reference bindings.
    pub bindings: Vec<ReferenceBinding>,
}

/// One subtype of a polymorphic value: its discriminator value and its extension fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subtype {
    /// The discriminator value that selects it.
    pub value: String,
    /// Its extension fields.
    pub fields: Vec<Field>,
    /// Its extension version, in a collection's polymorphic mapping only.
    pub extension_version: Option<i32>,
}

/// One column of a result, or one nested field, element or extension field of one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    /// The name, unique within its level without regard to case.
    pub name: String,
    /// The type.
    pub mql_type: Type,
    /// The flags.
    pub flags: FieldFlags,
    /// The `CreatedBy` marker: the field holds a row's `CreatedBy` attribution bytes.
    pub created_by: bool,
    /// A `VECTOR`'s dimension.
    pub dimensions: Option<usize>,
    /// An `OBJECT`'s nested fields.
    pub fields: Vec<Field>,
    /// An `ARRAY`'s element field.
    pub element: Option<Box<Field>>,
    /// The foreign key the reference flag declares.
    pub reference: Option<Reference>,
    /// The enum's identity, when the enum flag is set.
    pub enum_id: Option<Uuid>,
    /// The named type's identity, when the named-type flag is set.
    pub type_id: Option<Uuid>,
    /// The base field whose text selects a polymorphic value's subtype.
    pub discriminator: Option<String>,
    /// A polymorphic value's subtypes.
    pub subtypes: Vec<Subtype>,
    /// The declared default as MQL text.
    pub default: Option<String>,
    /// A computed column's expression.
    pub computed: Option<Computed>,
    /// The checks an `OBJECT` carries from its named type.
    pub checks: Vec<ObjectCheck>,
}

impl Field {
    /// A field with only a name, a type and flags, as a test or a scripted server describes one.
    #[must_use]
    pub fn new(name: impl Into<String>, mql_type: Type, flags: FieldFlags) -> Self {
        Self {
            name: name.into(),
            mql_type,
            flags,
            created_by: false,
            dimensions: None,
            fields: Vec::new(),
            element: None,
            reference: None,
            enum_id: None,
            type_id: None,
            discriminator: None,
            subtypes: Vec::new(),
            default: None,
            computed: None,
            checks: Vec::new(),
        }
    }

    /// Whether the field may be NULL; presence itself comes from each row's null bitmap. An array's element field never
    /// is, since no element is ever NULL.
    #[must_use]
    pub fn is_nullable(&self) -> bool {
        self.flags.contains(FieldFlags::NULLABLE)
    }

    /// Whether the field is the primary key.
    #[must_use]
    pub fn is_primary_key(&self) -> bool {
        self.flags.contains(FieldFlags::PRIMARY_KEY)
    }

    /// Whether an `OBJECT` value, or an `ARRAY`'s elements, are polymorphic envelopes.
    #[must_use]
    pub fn is_polymorphic(&self) -> bool {
        self.flags.contains(FieldFlags::POLYMORPHIC)
    }

    /// Whether each value is a pinned reference.
    #[must_use]
    pub fn is_pinned(&self) -> bool {
        self.flags.contains(FieldFlags::PINNED)
    }

    /// Whether the engine filled the field, such as `Meta` or `Envelope`.
    #[must_use]
    pub fn is_engine_managed(&self) -> bool {
        self.flags.contains(FieldFlags::ENGINE_MANAGED)
    }

    pub(crate) fn is_envelope(&self) -> bool {
        self.name == "Envelope" && self.is_engine_managed() && self.mql_type == Type::Bytes
    }

    fn key_type(&self) -> Type {
        self.element.as_ref().map_or(self.mql_type, |e| e.mql_type)
    }
}

/// A polymorphic collection's mapping: the discriminator field and the subtypes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolymorphicMapping {
    /// The discriminator field's name.
    pub discriminator: String,
    /// The subtypes.
    pub subtypes: Vec<Subtype>,
}

/// How a read of a statement read its collection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadMode {
    /// The current versions.
    Current,
    /// The versions valid at one instant.
    AsOf,
    /// The versions valid within a range.
    Range,
    /// The last version per document within a range.
    LastPer,
    /// An instant per row.
    PerRow,
    /// No mode the engine names.
    Unknown,
}

/// One read of a statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Read {
    /// The read's mode.
    pub mode: ReadMode,
    /// The stored collection read, or 0 for a relation that is no stored collection.
    pub collection_id: i32,
    /// An `AsOf` read's instant, in ticks.
    pub at: Option<i64>,
    /// A `Range` or `LastPer` read's start and end, in ticks.
    pub range: Option<(i64, i64)>,
    /// Where the read's `Meta.ValidFrom` lies in each row, as ordinals; empty when the row does not carry it.
    pub valid_from: Vec<u16>,
    /// Where the read's `Meta.ValidTo` lies in each row; empty when the row does not carry it.
    pub valid_to: Vec<u16>,
}

/// Which reads the values at `path` in the rows came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadEntry {
    /// The place in the rows, as ordinals.
    pub path: Vec<u16>,
    /// Whether the values were computed from rows of several reads rather than passed from one.
    pub computed: bool,
    /// The reads, as indices.
    pub reads: Vec<u16>,
}

/// The reads a statement made and which of them each column's values came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadSources {
    /// The reads.
    pub reads: Vec<Read>,
    /// The entries.
    pub entries: Vec<ReadEntry>,
}

/// The description of a result's columns (`result-schema.md`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultSchema {
    /// The collection schema version the rows were read under; informative only.
    pub version: i32,
    /// The header's collection flags.
    pub collection_flags: u16,
    /// The top-level columns, in row order.
    pub fields: Vec<Field>,
    /// A polymorphic collection's mapping, when the rows are that collection's rows.
    pub polymorphic: Option<PolymorphicMapping>,
    /// The read sources, when the request asked for them.
    pub read_sources: Option<ReadSources>,
}

impl ResultSchema {
    /// The top-level column names, in row order.
    #[must_use = "an iterator does nothing until it is read"]
    pub fn names(&self) -> impl ExactSizeIterator<Item = &str> {
        self.fields.iter().map(|f| f.name.as_str())
    }
}

const COLLECTION_POLYMORPHIC: u16 = 0x0001;
const COLLECTION_RESERVED: u16 = 0x0002;
const COLLECTION_READ_SOURCES: u16 = 0x0004;
const COLLECTION_EXTENDED_FLAGS: u16 = 0x0008;

const MAX_FIELDS: i16 = 1028;
const MAX_DEPTH: usize = 32;
const MAX_SUBTYPES: i16 = 1024;
const MAX_CHECKS: i16 = 256;
const MAX_BINDINGS: i32 = 4096;
const MAX_BINDING_PATH: usize = 4096;
const MAX_BINDING_MEMBER: usize = 1024;
const MAX_PATH_DEPTH: u8 = 33;
const MAX_ORDINAL: u16 = 1027;

struct Parser<'a> {
    r: Reader<'a>,
    extended: bool,
    marker_seen: bool,
}

/// Parses a result schema payload, the body of a `ResultSchema` frame after its request identifier, refusing every
/// payload the result-schema page calls malformed.
pub fn decode_result_schema(payload: &[u8]) -> std::result::Result<ResultSchema, ProtocolError> {
    let mut p = Parser { r: Reader::new(payload, "a result schema"), extended: false, marker_seen: false };
    p.parse()
}

impl Parser<'_> {
    fn fail(&self, message: impl fmt::Display) -> ProtocolError {
        self.r.fail(message)
    }

    fn parse(&mut self) -> Result<ResultSchema> {
        if self.r.u8("the magic")? != 0xFF {
            return Err(self.fail("it does not begin with the magic byte FF"));
        }
        if self.r.u8("the format version")? != 1 {
            return Err(self.fail("it is not of format version 1"));
        }
        let version = self.r.i32("the schema version")?;
        if version < 0 {
            return Err(self.fail(format_args!("it has the negative schema version {version}")));
        }
        let flags = self.r.u16("the collection flags")?;
        if flags & !0x000F != 0 || flags & COLLECTION_RESERVED != 0 {
            return Err(self.fail(format_args!("it sets undefined collection flags 0x{flags:04x}")));
        }
        self.extended = flags & COLLECTION_EXTENDED_FLAGS != 0;
        let mut mapping = None;
        if flags & COLLECTION_POLYMORPHIC != 0 {
            let discriminator = self.r.text_i16("the polymorphic mapping's discriminator")?.to_owned();
            if is_blank(&discriminator) {
                return Err(self.fail("its polymorphic mapping's discriminator name is blank"));
            }
            let subtypes = self.subtypes(0, true, "its polymorphic mapping")?;
            mapping = Some(PolymorphicMapping { discriminator, subtypes });
        }
        let fields = self.fields(0)?;
        if let Some(mapping) = &mapping {
            self.check_discriminator(&fields, &mapping.discriminator, "its polymorphic mapping")?;
            self.check_extensions(&fields, &mapping.subtypes, "its polymorphic mapping")?;
            if !fields.iter().any(Field::is_envelope) {
                return Err(self.fail("its polymorphic mapping comes without the engine-managed BYTES column Envelope"));
            }
        }
        let read_sources = if flags & COLLECTION_READ_SOURCES != 0 { Some(self.read_sources(&fields)?) } else { None };
        self.r.finish()?;
        if self.extended && !self.marker_seen {
            return Err(self.fail("it sets the extended-flags bit while no field sets the CreatedBy marker"));
        }
        Ok(ResultSchema { version, collection_flags: flags, fields, polymorphic: mapping, read_sources })
    }

    fn count(&mut self, field: &str, low: i16, high: i16) -> Result<usize> {
        let n = self.r.i16(field)?;
        if n < low || n > high {
            return Err(self.fail(format_args!("its {field} is {n}, outside {low} to {high}")));
        }
        Ok(usize::try_from(n).unwrap_or(0))
    }

    fn fields(&mut self, depth: usize) -> Result<Vec<Field>> {
        let n = self.count("field count", 0, MAX_FIELDS)?;
        let mut fields = Vec::with_capacity(n.min(64));
        for _ in 0..n {
            fields.push(self.field(depth)?);
        }
        self.unique(fields.iter().map(|f| f.name.as_str()), "the field name")?;
        Ok(fields)
    }

    fn unique<'n>(&self, names: impl Iterator<Item = &'n str>, what: &str) -> Result<()> {
        let mut seen = HashSet::new();
        for name in names {
            if !seen.insert(fold_case(name)) {
                return Err(self.fail(format_args!("it repeats {what} {name:?} without regard to case")));
            }
        }
        Ok(())
    }

    fn subtypes(&mut self, depth: usize, with_version: bool, owner: &str) -> Result<Vec<Subtype>> {
        let n = self.count("subtype count", 1, MAX_SUBTYPES)?;
        let mut subtypes = Vec::with_capacity(n.min(16));
        for _ in 0..n {
            let value = self.r.text_i16("a discriminator value")?.to_owned();
            if is_blank(&value) {
                return Err(self.fail(format_args!("{owner} has a blank discriminator value")));
            }
            let extension_version = if with_version {
                let v = self.r.i32("an extension version")?;
                if v < 0 {
                    return Err(self.fail(format_args!("{owner} has the negative extension version {v}")));
                }
                Some(v)
            } else {
                None
            };
            let fields = self.fields(depth)?;
            subtypes.push(Subtype { value, fields, extension_version });
        }
        self.unique(subtypes.iter().map(|s| s.value.as_str()), "the discriminator value")?;
        Ok(subtypes)
    }

    fn bindings(&mut self) -> Result<Vec<ReferenceBinding>> {
        let length = self.r.i32("the reference bindings' length")?;
        let length = usize::try_from(length)
            .ok()
            .filter(|n| *n >= 5 && *n <= self.r.remaining())
            .ok_or_else(|| self.fail(format_args!("its reference bindings have the length {length}")))?;
        let end = self.r.position() + length;
        if self.r.u8("the reference bindings' format")? != 1 {
            return Err(self.fail("its reference bindings are not of format 1"));
        }
        let n = self.r.i32("the reference binding count")?;
        if !(0..=MAX_BINDINGS).contains(&n) {
            return Err(self.fail(format_args!("it has {n} reference bindings, outside 0 to 4,096")));
        }
        let mut out = Vec::new();
        let mut paths = HashSet::new();
        for _ in 0..n {
            let path_length = self.r.length_i32("a binding path's length")?;
            if !(1..=MAX_BINDING_PATH).contains(&path_length) {
                return Err(self.fail(format_args!("a binding path is {path_length} bytes, outside 1 to 4,096")));
            }
            let path = self.r.text(path_length, "a binding path")?.to_owned();
            if !path.starts_with('$') {
                return Err(self.fail(format_args!("the binding path {path:?} does not start with $")));
            }
            if !paths.insert(path.clone()) {
                return Err(self.fail(format_args!("a reference-binding set repeats the path {path:?}")));
            }
            let kind = match self.r.u8("a binding kind")? {
                1 => BindingKind::Collection,
                2 => BindingKind::Enum,
                3 => BindingKind::NamedType,
                4 => BindingKind::View,
                5 => BindingKind::MaterializedView,
                6 => BindingKind::EnumMember,
                k => return Err(self.fail(format_args!("{k} is no reference-binding kind"))),
            };
            let collection_id = self.r.i32("a binding's collection identity")?;
            let definition_id = self.r.guid("a binding's definition identity")?;
            if kind == BindingKind::Collection {
                if collection_id <= 0 || !definition_id.is_nil() {
                    return Err(
                        self.fail("a collection binding needs a positive collection identity and no definition")
                    );
                }
            } else if collection_id != 0 || definition_id.is_nil() {
                return Err(
                    self.fail("a binding other than a collection needs a definition identity and no collection")
                );
            }
            let member = if kind == BindingKind::EnumMember {
                let n = self.r.length_i32("an enum member's length")?;
                if !(1..=MAX_BINDING_MEMBER).contains(&n) {
                    return Err(self.fail(format_args!("an enum member binding is {n} bytes, outside 1 to 1,024")));
                }
                Some(self.r.text(n, "an enum member")?.to_owned())
            } else {
                None
            };
            out.push(ReferenceBinding { path, kind, collection_id, definition_id, member });
        }
        if self.r.position() != end {
            return Err(self.fail("its reference bindings do not fill their length exactly"));
        }
        Ok(out)
    }

    fn field(&mut self, depth: usize) -> Result<Field> {
        if depth > MAX_DEPTH {
            return Err(self.fail("it nests deeper than depth 32"));
        }
        let type_byte = self.r.u8("a field type")?;
        let mql_type =
            Type::from_byte(type_byte).ok_or_else(|| self.fail(format_args!("0x{type_byte:02x} is no field type")))?;
        let flags = FieldFlags(self.r.u16("a field's flags")?);
        let mut f = Field::new(String::new(), mql_type, flags);
        if self.extended {
            let extended = self.r.u8("a field's extended flags")?;
            if extended & 0xFE != 0 {
                return Err(self.fail(format_args!("a field sets undefined extended flags 0x{extended:02x}")));
            }
            f.created_by = extended & 1 != 0;
            self.marker_seen |= f.created_by;
        }
        self.r.text_i16("a field name")?.clone_into(&mut f.name);
        // A field path reads `.` as its separator and `[` and `]` as its element markers, so no field name holds them.
        if is_blank(&f.name) || f.name.contains(['.', '[', ']']) {
            return Err(self.fail(format_args!("{:?} is no field name", f.name)));
        }
        match mql_type {
            Type::Vector => {
                let n = self.r.i32("a VECTOR's dimensions")?;
                let n = usize::try_from(n)
                    .ok()
                    .filter(|n| (1..=MAX_VECTOR_DIMENSIONS).contains(n))
                    .ok_or_else(|| self.fail(format_args!("a VECTOR has {n} dimensions, outside 1 to 32,768")))?;
                f.dimensions = Some(n);
            }
            Type::Object => f.fields = self.fields(depth + 1)?,
            Type::Array => {
                // No element is ever NULL, so no element field is nullable, at any depth and in any shape; each
                // element field, an inner array's included, is read through here. An array of pins sets the pinned
                // flag on the ARRAY whose elements are the pins, so the element field of an array of arrays of pins
                // sets it, and the element field of the pins never does.
                let element = self.field(depth + 1)?;
                if element.is_nullable() {
                    return Err(self.fail(format_args!(
                        "the element of the ARRAY {:?} sets the nullable flag, which no element sets",
                        f.name
                    )));
                }
                if element.is_pinned() && element.mql_type != Type::Array {
                    return Err(self.fail(format_args!(
                        "the element of the ARRAY {:?} sets the pinned flag, which only an ARRAY of pins sets",
                        f.name
                    )));
                }
                f.element = Some(Box::new(element));
            }
            _ => {}
        }
        self.sections(&mut f, depth)?;
        self.validate(&f)?;
        Ok(f)
    }

    /// The flag-gated sections, in the order the flags select them.
    fn sections(&mut self, f: &mut Field, depth: usize) -> Result<()> {
        let flags = f.flags;
        if flags.contains(FieldFlags::REFERENCE) {
            let target_id = self.r.i32("a reference's target")?;
            if target_id < 0 {
                return Err(self.fail(format_args!("a reference has the negative target identity {target_id}")));
            }
            let pending_target = if target_id == 0 {
                let name = self.r.text_i16("a pending reference's target")?.to_owned();
                if is_blank(&name) {
                    return Err(self.fail("a pending reference names a blank target"));
                }
                Some(name)
            } else {
                None
            };
            let remove_action = self.r.text_i16("a reference's remove action")?.to_owned();
            if !matches!(remove_action.as_str(), "" | "Restrict" | "Cascade" | "SetNull") {
                return Err(self.fail(format_args!("{remove_action:?} is no remove action")));
            }
            f.reference = Some(Reference { target_id, pending_target, remove_action });
        }
        if flags.contains(FieldFlags::ENUM) {
            f.enum_id = Some(self.r.nonzero_guid("an enum identity")?);
        }
        if flags.contains(FieldFlags::NAMED_TYPE) {
            f.type_id = Some(self.r.nonzero_guid("a named-type identity")?);
        }
        if flags.contains(FieldFlags::DISCRIMINATOR) {
            f.discriminator = Some(self.r.text_i16("a discriminator")?.to_owned());
        }
        if flags.contains(FieldFlags::SUBTYPES) {
            let owner = format!("the field {:?}", f.name);
            f.subtypes = self.subtypes(depth + 1, false, &owner)?;
        }
        if flags.contains(FieldFlags::DEFAULT) {
            let default = self.r.text_i16("a default")?.to_owned();
            if is_blank(&default) {
                return Err(self.fail(format_args!("the field {:?} has a blank default", f.name)));
            }
            f.default = Some(default);
        }
        if flags.contains(FieldFlags::COMPUTED) {
            let expression = self.r.text_i16("a computed expression")?.to_owned();
            if is_blank(&expression) {
                return Err(self.fail(format_args!("the field {:?} has a blank computed expression", f.name)));
            }
            let stored = match self.r.u8("a computed column's storage")? {
                0 => false,
                1 => true,
                s => return Err(self.fail(format_args!("{s} is no computed-column storage"))),
            };
            let bindings = self.bindings()?;
            f.computed = Some(Computed { expression, stored, bindings });
        }
        if flags.contains(FieldFlags::OBJECT_CHECKS) {
            let n = self.count("object check count", 1, MAX_CHECKS)?;
            for _ in 0..n {
                let name = self.r.text_i16("a check's name")?.to_owned();
                let expression = self.r.text_i16("a check's expression")?.to_owned();
                if is_blank(&expression) {
                    return Err(self.fail(format_args!("the field {:?} has a check with a blank expression", f.name)));
                }
                let bindings = self.bindings()?;
                f.checks.push(ObjectCheck { name, expression, bindings });
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn validate(&self, f: &Field) -> Result<()> {
        let (flags, name, t) = (f.flags, f.name.as_str(), f.mql_type);
        let has = |flag: FieldFlags| flags.contains(flag);
        let refuse = |message: String| Err(self.fail(message));
        if has(FieldFlags::PRIMARY_KEY)
            && (flags.intersects(
                FieldFlags::NULLABLE
                    | FieldFlags::COMPUTED
                    | FieldFlags::ENGINE_MANAGED
                    | FieldFlags::PINNED
                    | FieldFlags::DEFAULT,
            ) || !t.is_key_type())
        {
            return refuse(format!(
                "the primary key {name:?} is nullable, computed, engine-managed, pinned, defaulted or of no key type"
            ));
        }
        if has(FieldFlags::AUTO_INCREMENT) && (!has(FieldFlags::PRIMARY_KEY) || !matches!(t, Type::Int32 | Type::Int64))
        {
            return refuse(format!("auto-increment is on {name:?}, which is no INT32 or INT64 primary key"));
        }
        if has(FieldFlags::SEQUENTIAL) && (!has(FieldFlags::PRIMARY_KEY) || t != Type::Guid) {
            return refuse(format!("sequential is on {name:?}, which is no GUID primary key"));
        }
        if has(FieldFlags::AUTO_INCREMENT) && has(FieldFlags::SEQUENTIAL) {
            return refuse(format!("the field {name:?} is both auto-increment and sequential"));
        }
        if has(FieldFlags::COMPUTED)
            && flags.intersects(FieldFlags::DEFAULT | FieldFlags::PINNED | FieldFlags::REFERENCE)
        {
            return refuse(format!("the computed field {name:?} declares a default, a pin or a reference"));
        }
        if has(FieldFlags::PINNED) && has(FieldFlags::DEFAULT) {
            return refuse(format!("the pinned field {name:?} declares a default"));
        }
        if let Some(reference) = &f.reference {
            if has(FieldFlags::PINNED) && reference.remove_action == "Cascade" {
                return refuse(format!("the pinned reference {name:?} uses the remove action Cascade"));
            }
            if reference.remove_action == "SetNull" && !has(FieldFlags::NULLABLE) {
                return refuse(format!("SetNull is on {name:?}, which is not nullable"));
            }
        }
        if has(FieldFlags::MATCH_FULL) && !has(FieldFlags::REFERENCE) {
            return refuse(format!("match full is set without a reference on {name:?}"));
        }
        if flags.intersects(FieldFlags::PINNED | FieldFlags::REFERENCE) && !f.key_type().is_key_type() {
            return refuse(format!("the pinned or reference field {name:?} has no key type"));
        }
        if has(FieldFlags::ENUM) && (!t.is_enum_type() || has(FieldFlags::NAMED_TYPE)) {
            return refuse(format!(
                "an enum identity is on {name:?}, which is no integer or GUID, or also has a named type"
            ));
        }
        if has(FieldFlags::NAMED_TYPE) && t != Type::Object {
            return refuse(format!("a named-type identity is on {name:?}, which is no OBJECT"));
        }
        if has(FieldFlags::OBJECT_CHECKS) && t != Type::Object {
            return refuse(format!("object checks are on {name:?}, which is no OBJECT"));
        }
        if f.created_by
            && (t != Type::Bytes || flags.intersects(FieldFlags::PINNED | FieldFlags::REFERENCE | FieldFlags::COMPUTED))
        {
            return refuse(format!("the CreatedBy marker is on {name:?}, which is no plain BYTES field"));
        }
        let polymorphism = flags.intersects(FieldFlags::POLYMORPHIC | FieldFlags::DISCRIMINATOR | FieldFlags::SUBTYPES);
        if t != Type::Object && t != Type::Array {
            if polymorphism {
                return refuse(format!("the {t} field {name:?} carries a polymorphic mapping"));
            }
            return Ok(());
        }
        let element = f.element.as_deref();
        if !has(FieldFlags::POLYMORPHIC) {
            if polymorphism {
                return refuse(format!(
                    "the field {name:?} carries a discriminator or subtypes without the polymorphic flag"
                ));
            }
            if element.is_some_and(|e| e.mql_type == Type::Object && e.is_polymorphic()) {
                return refuse(format!("the ARRAY {name:?} holds polymorphic elements without the polymorphic flag"));
            }
            return Ok(());
        }
        let owner = format!("the field {name:?}");
        if t == Type::Object {
            let Some(discriminator) = f.discriminator.as_deref().filter(|_| !f.subtypes.is_empty()) else {
                return refuse(format!("the polymorphic OBJECT {name:?} lacks a discriminator or subtypes"));
            };
            self.check_discriminator(&f.fields, discriminator, &owner)?;
            return self.check_extensions(&f.fields, &f.subtypes, &owner);
        }
        let Some(element) = element.filter(|e| e.mql_type == Type::Object && e.is_polymorphic()) else {
            return refuse(format!("the polymorphic ARRAY {name:?} does not hold polymorphic OBJECT elements"));
        };
        if has(FieldFlags::SUBTYPES) && !has(FieldFlags::DISCRIMINATOR) {
            return refuse(format!("the polymorphic ARRAY {name:?} repeats subtypes without a discriminator"));
        }
        if has(FieldFlags::DISCRIMINATOR) && f.discriminator != element.discriminator {
            return refuse(format!(
                "the polymorphic ARRAY {name:?} repeats a discriminator that differs from its element's"
            ));
        }
        if !f.subtypes.is_empty() && f.subtypes != element.subtypes {
            return refuse(format!("the polymorphic ARRAY {name:?} repeats subtypes that differ from its element's"));
        }
        Ok(())
    }

    fn check_discriminator(&self, fields: &[Field], name: &str, owner: &str) -> Result<()> {
        let folded = fold_case(name);
        let target = fields.iter().find(|f| fold_case(&f.name) == folded);
        match target {
            Some(t)
                if t.mql_type == Type::String
                    && !t.flags.intersects(FieldFlags::COMPUTED | FieldFlags::ENGINE_MANAGED | FieldFlags::DEFAULT) =>
            {
                Ok(())
            }
            _ => {
                Err(self.fail(format_args!("{owner} names the discriminator {name:?}, which is no plain STRING field")))
            }
        }
    }

    fn check_extensions(&self, fields: &[Field], subtypes: &[Subtype], owner: &str) -> Result<()> {
        let base: HashSet<String> = fields.iter().map(|f| fold_case(&f.name)).collect();
        for subtype in subtypes {
            if let Some(f) = subtype.fields.iter().find(|f| base.contains(&fold_case(&f.name))) {
                return Err(self.fail(format_args!(
                    "{owner} has a subtype {:?} that repeats the base field {:?}",
                    subtype.value, f.name
                )));
            }
        }
        Ok(())
    }

    fn resolve<'f>(&self, path: &[u16], fields: &'f [Field]) -> Result<&'f Field> {
        let mut level = fields;
        let mut target = None;
        for (i, ordinal) in path.iter().enumerate() {
            let Some(field) = level.get(usize::from(*ordinal)) else {
                return Err(self
                    .fail(format_args!("a read-source path names ordinal {ordinal}, which its level does not have")));
            };
            if i + 1 < path.len() {
                if field.mql_type != Type::Object {
                    return Err(self.fail("a read-source path passes through a field that is no OBJECT"));
                }
                level = &field.fields;
            }
            target = Some(field);
        }
        target.ok_or_else(|| self.fail("a read-source path is empty"))
    }

    fn path(&mut self, what: &str) -> Result<Vec<u16>> {
        let depth = self.r.u8(&format!("{what}'s depth"))?;
        if depth > MAX_PATH_DEPTH {
            return Err(self.fail(format_args!("a read-source path is {depth} ordinals deep, above 33")));
        }
        let mut path = Vec::with_capacity(usize::from(depth));
        for _ in 0..depth {
            let ordinal = self.r.u16(&format!("{what}'s ordinal"))?;
            if ordinal > MAX_ORDINAL {
                return Err(self.fail("a read-source path ordinal is above 1,027"));
            }
            path.push(ordinal);
        }
        Ok(path)
    }

    fn ticks(&mut self, what: &str) -> Result<i64> {
        let v = self.r.i64(what)?;
        if !(0..=MAX_TICKS).contains(&v) {
            return Err(self.fail(format_args!("a read source's {what} {v} lies outside the DATETIME range")));
        }
        Ok(v)
    }

    fn version_path(&mut self, fields: &[Field], what: &str) -> Result<Vec<u16>> {
        let path = self.path(what)?;
        if !path.is_empty() && self.resolve(&path, fields)?.mql_type != Type::DateTime {
            return Err(self.fail(format_args!("a read's {what} path does not end at a DATETIME field")));
        }
        Ok(path)
    }

    fn read_sources(&mut self, fields: &[Field]) -> Result<ReadSources> {
        let mut sources = ReadSources { reads: Vec::new(), entries: Vec::new() };
        let read_count = self.r.u16("the read count")?;
        for _ in 0..read_count {
            let mode = match self.r.u8("a read's mode")? {
                0 => ReadMode::Current,
                1 => ReadMode::AsOf,
                2 => ReadMode::Range,
                3 => ReadMode::LastPer,
                4 => ReadMode::PerRow,
                5 => ReadMode::Unknown,
                m => return Err(self.fail(format_args!("{m} is no read mode"))),
            };
            let collection_id = self.r.i32("a read's collection")?;
            if collection_id < 0 {
                return Err(self.fail(format_args!("a read names the negative collection {collection_id}")));
            }
            let mut read =
                Read { mode, collection_id, at: None, range: None, valid_from: Vec::new(), valid_to: Vec::new() };
            match mode {
                ReadMode::AsOf => read.at = Some(self.ticks("instant")?),
                ReadMode::Range | ReadMode::LastPer => {
                    let (from, to) = (self.ticks("start")?, self.ticks("end")?);
                    if from >= to {
                        return Err(self.fail("a read's range does not start before it ends"));
                    }
                    read.range = Some((from, to));
                }
                _ => {}
            }
            read.valid_from = self.version_path(fields, "ValidFrom")?;
            read.valid_to = self.version_path(fields, "ValidTo")?;
            if sources.reads.contains(&read) {
                return Err(self.fail("two reads of its read sources hold the same values"));
            }
            sources.reads.push(read);
        }
        let entry_count = self.r.u16("the entry count")?;
        let mut next = 0usize;
        let mut previous: Option<Vec<u16>> = None;
        for _ in 0..entry_count {
            let path = self.path("an entry path")?;
            if path.is_empty() {
                return Err(self.fail("a read-source entry has an empty path"));
            }
            self.resolve(&path, fields)?;
            if let Some(previous) = &previous
                && (path <= *previous || path.starts_with(previous))
            {
                return Err(
                    self.fail("its read-source entries are not in strictly ascending order of paths that do not nest")
                );
            }
            let computed = match self.r.u8("an entry kind")? {
                0 => false,
                1 => true,
                k => return Err(self.fail(format_args!("{k} is no read-source entry kind"))),
            };
            let mut reads = Vec::new();
            if computed {
                let n = self.r.u16("an entry's read count")?;
                if n < 1 {
                    return Err(self.fail("a computed read-source entry names no read"));
                }
                for j in 0..n {
                    let index = self.r.u16("an entry's read")?;
                    if j > 0 && reads.last().is_some_and(|last| index <= *last) {
                        return Err(
                            self.fail("a computed read-source entry's reads are not in strictly ascending order")
                        );
                    }
                    reads.push(index);
                }
            } else {
                reads.push(self.r.u16("an entry's read")?);
            }
            for index in &reads {
                let index = usize::from(*index);
                if index >= sources.reads.len() {
                    return Err(
                        self.fail(format_args!("a read-source entry names read {index} of {}", sources.reads.len()))
                    );
                }
                match index.cmp(&next) {
                    Ordering::Equal => next += 1,
                    Ordering::Greater => {
                        return Err(self.fail("its reads are not numbered in the order the entries first name them"));
                    }
                    Ordering::Less => {}
                }
            }
            previous = Some(path.clone());
            sources.entries.push(ReadEntry { path, computed, reads });
        }
        if next != sources.reads.len() {
            return Err(self.fail("a read of its read sources is named by no entry"));
        }
        Ok(sources)
    }
}
