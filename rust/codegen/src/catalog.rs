// SPDX-License-Identifier: Apache-2.0

//! The catalog generation reads, only through MQL, from `[Mnemic].[Collections]`, `[Mnemic].[Enums]` and
//! `[Mnemic].[Types]` (`system-collections.md`), read again when the schema level moves while it is read.

use mnemic::{Object, Row, Value};

use crate::Error;

/// What generation reads, with the system collections' own names, so a saved catalog generates what the server it
/// came from does. It holds no identity or counter that differs between two databases of the same schema.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Catalog {
    /// The server's release.
    pub server_version: String,
    /// The database.
    pub database: String,
    /// The database's schema level.
    pub schema_level: i32,
    /// The rows of `[Mnemic].[Collections]`.
    pub collections: Vec<Collection>,
    /// The rows of `[Mnemic].[Enums]`.
    pub enums: Vec<Enum>,
    /// The rows of `[Mnemic].[Types]`.
    pub types: Vec<NamedType>,
}

/// A row of `[Mnemic].[Collections]`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Collection {
    /// `[Namespace].[Collection]`.
    pub name: String,
    /// The primary key's plain name.
    pub primary_key: String,
    /// Whether the collection is temporal.
    pub is_temporal: bool,
    /// The discriminator's plain name, for a polymorphic collection.
    pub discriminator: Option<String>,
    /// A polymorphic collection's subtypes.
    pub sub_types: Vec<String>,
    /// The fields, flat, each after its parent.
    pub fields: Vec<Field>,
}

/// An entry of a `Fields` list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct Field {
    /// `Address.City`, `Lines[].Sku`.
    pub field_path: String,
    /// The collection-level subtype the field belongs to.
    pub sub_type: Option<String>,
    /// The field's own name.
    pub field_name: String,
    /// Its MQL type.
    pub field_type: String,
    /// Whether it may be NULL.
    pub is_nullable: bool,
    /// Whether it is the primary key.
    pub is_primary_key: bool,
    /// The enum its values are members of.
    pub enum_name: Option<String>,
    /// The named type an `OBJECT` is declared with.
    pub type_name: Option<String>,
    /// An `ARRAY`'s innermost element type.
    pub array_element_type: Option<String>,
    /// An `ARRAY`'s dimensions.
    pub array_dimensions: Option<i64>,
    /// A `VECTOR`'s dimensions.
    pub vector_dimensions: Option<i64>,
    /// Whether an `OBJECT` is polymorphic.
    pub is_polymorphic: bool,
    /// A polymorphic `OBJECT`'s discriminator.
    pub discriminator_field_name: Option<String>,
    /// A polymorphic `OBJECT`'s subtypes.
    pub sub_types: Vec<String>,
    /// The collection a reference refers to.
    pub referenced_collection: Option<String>,
    /// Whether a reference is pinned to a revision.
    pub is_pinned: bool,
    /// Whether the field is computed.
    pub is_computed: bool,
    /// Whether a computed field is stored.
    pub is_stored_computed: bool,
    /// Its default, as MQL writes it.
    pub default_value: Option<String>,
}

/// A row of `[Mnemic].[Enums]`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Enum {
    /// `[Namespace].[Enum]` or `[Enum]`.
    pub name: String,
    /// `INT8` to `INT64`, or `GUID`.
    pub underlying_type: String,
    /// The members, in order.
    pub values: Vec<EnumValue>,
}

/// One member of an enum: its canonical value text and its label.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnumValue {
    /// The value, as text.
    pub value: String,
    /// The label.
    pub description: String,
}

/// A row of `[Mnemic].[Types]`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NamedType {
    /// `[Namespace].[Type]`.
    pub name: String,
    /// Its fields.
    pub fields: Vec<Field>,
}

const COLLECTIONS: &str = "FROM [Mnemic].[Collections] ORDER BY [Name] \
                           SELECT [Name], [PrimaryKey], [IsTemporal], [Discriminator], [SubTypes], [Fields]";
const ENUMS: &str = "FROM [Mnemic].[Enums] ORDER BY [Name] SELECT [Name], [UnderlyingType], [Values]";
const TYPES: &str = "FROM [Mnemic].[Types] ORDER BY [Name] SELECT [Name], [Fields]";
const ATTEMPTS: usize = 3;

impl Catalog {
    /// Reads the catalog of the database a connection is bound to. The three system collections are read one after
    /// another; a migration that lands meanwhile moves the schema level, and the catalog is read again, up to three
    /// times.
    pub fn read(conn: &mnemic::blocking::Connection) -> Result<Self, Error> {
        for _ in 0..ATTEMPTS {
            let level = conn.schema_level();
            let mut catalog = Self {
                server_version: conn.server_version(),
                database: conn.database().to_owned(),
                schema_level: level,
                ..Self::default()
            };
            for row in conn.execute(COLLECTIONS)?.rows() {
                catalog.collections.push(Collection {
                    name: text(row, "Name"),
                    primary_key: text(row, "PrimaryKey"),
                    is_temporal: boolean(row, "IsTemporal"),
                    discriminator: optional(row.value("Discriminator")),
                    sub_types: texts(row.value("SubTypes"), "SubTypes")?,
                    fields: fields(row.value("Fields"))?,
                });
            }
            for row in conn.execute(ENUMS)?.rows() {
                catalog.enums.push(Enum {
                    name: text(row, "Name"),
                    underlying_type: text(row, "UnderlyingType"),
                    values: enum_values(row.value("Values"))?,
                });
            }
            for row in conn.execute(TYPES)?.rows() {
                catalog.types.push(NamedType { name: text(row, "Name"), fields: fields(row.value("Fields"))? });
            }
            if conn.schema_level() == level {
                catalog.sort();
                return Ok(catalog);
            }
        }
        Err(Error::new("the catalog kept changing while it was read: run the generator again once migrations end"))
    }

    /// Orders every entity by its name, byte for byte, as generation does.
    pub fn sort(&mut self) {
        self.collections.sort_by(|a, b| a.name.cmp(&b.name));
        self.enums.sort_by(|a, b| a.name.cmp(&b.name));
        self.types.sort_by(|a, b| a.name.cmp(&b.name));
    }
}

fn text(row: &Row, name: &str) -> String {
    row.value(name).and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn boolean(row: &Row, name: &str) -> bool {
    matches!(row.value(name), Some(Value::Bool(true)))
}

fn optional(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_owned)
}

/// A list of names, each element read as the STRING it is: an element is never NULL, so one of another type is
/// refused rather than dropped, which would generate fewer subtypes than the catalog lists.
fn texts(value: Option<&Value>, what: &str) -> Result<Vec<String>, Error> {
    let Some(Value::Array(items)) = value else {
        return Ok(Vec::new());
    };
    items
        .iter()
        .map(|item| item.as_str().map(str::to_owned).ok_or_else(|| Error::new(format!("a {what} entry is no STRING"))))
        .collect()
}

/// An enum's members, each element read as the OBJECT it is, refused rather than dropped otherwise.
fn enum_values(value: Option<&Value>) -> Result<Vec<EnumValue>, Error> {
    let Some(Value::Array(items)) = value else {
        return Ok(Vec::new());
    };
    items
        .iter()
        .map(|item| {
            let o = item.as_object().ok_or_else(|| Error::new("a Values entry is no object"))?;
            Ok(EnumValue { value: object_text(o, "Value"), description: object_text(o, "Description") })
        })
        .collect()
}

fn object_text(o: &Object, name: &str) -> String {
    o.get(name).and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn integer(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Int8(v) => Some(i64::from(*v)),
        Value::Int16(v) => Some(i64::from(*v)),
        Value::Int32(v) => Some(i64::from(*v)),
        Value::Int64(v) => Some(*v),
        _ => None,
    }
}

fn fields(value: Option<&Value>) -> Result<Vec<Field>, Error> {
    let Some(Value::Array(items)) = value else {
        return Ok(Vec::new());
    };
    items
        .iter()
        .map(|item| {
            let o = item.as_object().ok_or_else(|| Error::new("a Fields entry is no object"))?;
            let flag = |name: &str| matches!(o.get(name), Some(Value::Bool(true)));
            Ok(Field {
                field_path: object_text(o, "FieldPath"),
                sub_type: optional(o.get("SubType")),
                field_name: object_text(o, "FieldName"),
                field_type: object_text(o, "FieldType"),
                is_nullable: flag("IsNullable"),
                is_primary_key: flag("IsPrimaryKey"),
                enum_name: optional(o.get("EnumName")),
                type_name: optional(o.get("TypeName")),
                array_element_type: optional(o.get("ArrayElementType")),
                array_dimensions: integer(o.get("ArrayDimensions")),
                vector_dimensions: integer(o.get("VectorDimensions")),
                is_polymorphic: flag("IsPolymorphic"),
                discriminator_field_name: optional(o.get("DiscriminatorFieldName")),
                sub_types: texts(o.get("SubTypes"), "SubTypes")?,
                referenced_collection: optional(o.get("ReferencedCollection")),
                is_pinned: flag("IsPinned"),
                is_computed: flag("IsComputed"),
                is_stored_computed: flag("IsStoredComputed"),
                default_value: optional(o.get("DefaultValue")),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use mnemic::{Object, Value};

    use super::{enum_values, fields, texts};

    fn text(s: &str) -> Value {
        Value::String(s.to_owned())
    }

    #[test]
    fn an_element_the_catalog_lists_is_read_or_refused_never_dropped() {
        let subtypes = Value::Array(vec![text("Card"), text("Cash")]);
        assert_eq!(texts(Some(&subtypes), "SubTypes").unwrap(), ["Card", "Cash"]);
        let nothing: Vec<String> = Vec::new();
        assert_eq!(texts(Some(&Value::Null), "SubTypes").unwrap(), nothing, "a NULL list lists nothing");
        assert_eq!(texts(None, "SubTypes").unwrap(), nothing);
        for list in [Value::Array(vec![text("Card"), Value::Null]), Value::Array(vec![Value::Int32(1)])] {
            let refused = texts(Some(&list), "SubTypes").unwrap_err().to_string();
            assert!(refused.contains("SubTypes"), "{refused}");
        }
        let member = Value::Object(
            Object::new([("Value".to_owned(), text("1")), ("Description".to_owned(), text("Open"))]).unwrap(),
        );
        assert_eq!(enum_values(Some(&Value::Array(vec![member.clone()]))).unwrap().len(), 1);
        for list in [Value::Array(vec![member.clone(), Value::Null]), Value::Array(vec![member, text("Closed")])] {
            let refused = enum_values(Some(&list)).unwrap_err().to_string();
            assert!(refused.contains("Values"), "{refused}");
        }
        assert!(fields(Some(&Value::Array(vec![Value::Null]))).is_err(), "a Fields entry that is no object");
    }
}
