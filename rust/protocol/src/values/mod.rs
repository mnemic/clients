// SPDX-License-Identifier: Apache-2.0

//! The values a result holds, each in a type that holds every value of its MQL type exactly (`values.md`).

mod decimal;
mod temporal;
mod uuid;

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

pub use self::decimal::Decimal;
pub use self::temporal::{
    DateOnly, DateTime, MAX_DAY_NUMBER, MAX_OFFSET_MINUTES, MAX_TICKS, TICKS_PER_DAY, TICKS_PER_MINUTE,
    TICKS_PER_SECOND, TimeOnly, UNIX_EPOCH_DAY, UNIX_EPOCH_TICKS,
};
pub use self::uuid::Uuid;
use crate::error::ValueError;
use crate::schema::Type;

/// One value of a result: a column, a nested field, an array element or a key. Each variant holds its MQL type's
/// values exactly: floats keep their bits (a NaN's payload and a negative zero included), a `DECIMAL` its scale and
/// the sign of a zero, a `DATETIME` its 100-nanosecond instant and its offset.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// NULL.
    Null,
    /// A `BOOL`.
    Bool(bool),
    /// An `INT8`.
    Int8(i8),
    /// An `INT16`.
    Int16(i16),
    /// An `INT32`.
    Int32(i32),
    /// An `INT64`.
    Int64(i64),
    /// A `FLOAT32`.
    Float32(f32),
    /// A `FLOAT64`.
    Float64(f64),
    /// A `DECIMAL`.
    Decimal(Decimal),
    /// A `GUID`.
    Guid(Uuid),
    /// A `DATETIME`.
    DateTime(DateTime),
    /// A `DATEONLY`.
    DateOnly(DateOnly),
    /// A `TIMEONLY`.
    TimeOnly(TimeOnly),
    /// A `STRING`.
    String(String),
    /// A `BYTES` value.
    Bytes(Vec<u8>),
    /// A `VECTOR`'s finite components.
    Vector(Vec<f32>),
    /// An `OBJECT`: its fields in schema order; a polymorphic object's base fields and then its subtype's own.
    Object(Object),
    /// An `ARRAY`'s elements, none of them NULL.
    Array(Vec<Value>),
    /// A pinned reference: a key and the revision of the document it was written against.
    Pinned(PinnedReference),
}

impl Value {
    /// Whether the value is NULL.
    #[must_use]
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// The value's MQL type, `None` for NULL; a pinned reference reports its key's type.
    #[must_use]
    pub fn mql_type(&self) -> Option<Type> {
        Some(match self {
            Self::Null => return None,
            Self::Bool(_) => Type::Bool,
            Self::Int8(_) => Type::Int8,
            Self::Int16(_) => Type::Int16,
            Self::Int32(_) => Type::Int32,
            Self::Int64(_) => Type::Int64,
            Self::Float32(_) => Type::Float32,
            Self::Float64(_) => Type::Float64,
            Self::Decimal(_) => Type::Decimal,
            Self::Guid(_) => Type::Guid,
            Self::DateTime(_) => Type::DateTime,
            Self::DateOnly(_) => Type::DateOnly,
            Self::TimeOnly(_) => Type::TimeOnly,
            Self::String(_) => Type::String,
            Self::Bytes(_) => Type::Bytes,
            Self::Vector(_) => Type::Vector,
            Self::Object(_) => Type::Object,
            Self::Array(_) => Type::Array,
            Self::Pinned(pin) => pin.key().mql_type(),
        })
    }

    /// The text of a `STRING`.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text),
            _ => None,
        }
    }

    /// An `OBJECT`.
    #[must_use]
    pub fn as_object(&self) -> Option<&Object> {
        match self {
            Self::Object(object) => Some(object),
            _ => None,
        }
    }

    /// An `ARRAY`'s elements.
    #[must_use]
    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }
}

/// A primary key: in a pinned reference, and as a change notification's typed key, which only the seven key types
/// occur in (`push.md#document-keys`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// An `INT8` key.
    Int8(i8),
    /// An `INT16` key.
    Int16(i16),
    /// An `INT32` key.
    Int32(i32),
    /// An `INT64` key.
    Int64(i64),
    /// A `GUID` key.
    Guid(Uuid),
    /// A `STRING` key, possibly empty.
    String(String),
    /// A `BYTES` key, possibly empty.
    Bytes(Vec<u8>),
}

impl Key {
    /// The key's MQL type.
    #[must_use]
    pub fn mql_type(&self) -> Type {
        match self {
            Self::Int8(_) => Type::Int8,
            Self::Int16(_) => Type::Int16,
            Self::Int32(_) => Type::Int32,
            Self::Int64(_) => Type::Int64,
            Self::Guid(_) => Type::Guid,
            Self::String(_) => Type::String,
            Self::Bytes(_) => Type::Bytes,
        }
    }

    /// The key as a value.
    #[must_use]
    pub fn to_value(&self) -> Value {
        match self {
            Self::Int8(v) => Value::Int8(*v),
            Self::Int16(v) => Value::Int16(*v),
            Self::Int32(v) => Value::Int32(*v),
            Self::Int64(v) => Value::Int64(*v),
            Self::Guid(v) => Value::Guid(*v),
            Self::String(v) => Value::String(v.clone()),
            Self::Bytes(v) => Value::Bytes(v.clone()),
        }
    }
}

/// A pinned reference: the referenced document's key and the revision of it the reference was written against
/// (`rows.md#pinned-references`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PinnedReference {
    key: Key,
    revision: i64,
}

impl PinnedReference {
    /// The pin of `key` at `revision`, refusing a negative revision.
    pub fn new(key: Key, revision: i64) -> Result<Self, ValueError> {
        if revision < 0 {
            return Err(ValueError::new(format!("a pin's revision is 0 or more, not {revision}")));
        }
        Ok(Self { key, revision })
    }

    /// The referenced document's key.
    #[must_use]
    pub fn key(&self) -> &Key {
        &self.key
    }

    /// The revision the reference was written against.
    #[must_use]
    pub fn revision(&self) -> i64 {
        self.revision
    }
}

/// The names of one level of a result, shared by every row or object of that shape.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Names {
    list: Vec<String>,
    index: HashMap<String, usize>,
}

impl Names {
    pub(crate) fn new(list: Vec<String>) -> Arc<Self> {
        let mut index = HashMap::with_capacity(list.len());
        for (i, name) in list.iter().enumerate() {
            index.entry(name.clone()).or_insert(i);
        }
        Arc::new(Self { list, index })
    }

    pub(crate) fn list(&self) -> &[String] {
        &self.list
    }

    pub(crate) fn position(&self, name: &str) -> Option<usize> {
        self.index.get(name).copied()
    }
}

/// An `OBJECT`: named values in schema order. A polymorphic object holds its base fields and then its subtype's
/// own, a polymorphic collection's row's extension its subtype's fields.
#[derive(Clone, PartialEq)]
pub struct Object {
    names: Arc<Names>,
    values: Vec<Value>,
}

impl Object {
    pub(crate) fn from_parts(names: Arc<Names>, values: Vec<Value>) -> Self {
        debug_assert_eq!(names.list.len(), values.len());
        Self { names, values }
    }

    /// An object of these fields, in this order, refusing two fields of one name or names and values of different
    /// counts.
    pub fn new(fields: impl IntoIterator<Item = (String, Value)>) -> Result<Self, ValueError> {
        let (list, values): (Vec<String>, Vec<Value>) = fields.into_iter().unzip();
        let names = Names::new(list);
        if names.index.len() != names.list.len() {
            return Err(ValueError::new("an object holds two fields of one name"));
        }
        Ok(Self { names, values })
    }

    /// The number of fields.
    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether the object has no fields.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// The field names, in order.
    #[must_use]
    pub fn names(&self) -> &[String] {
        &self.names.list
    }

    /// The values, in field order.
    #[must_use]
    pub fn values(&self) -> &[Value] {
        &self.values
    }

    /// The values, in field order.
    #[must_use]
    pub fn into_values(self) -> Vec<Value> {
        self.values
    }

    /// The position of the field `name`, compared exactly.
    #[must_use]
    pub fn position(&self, name: &str) -> Option<usize> {
        self.names.index.get(name).copied()
    }

    /// The value of the field `name`, compared exactly.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.position(name).map(|i| &self.values[i])
    }

    /// Each field's name and value, in order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&str, &Value)> {
        self.names.list.iter().map(String::as_str).zip(self.values.iter())
    }
}

impl fmt::Debug for Object {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}
