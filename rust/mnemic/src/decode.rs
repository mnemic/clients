// SPDX-License-Identifier: Apache-2.0

//! Reading values as Rust types: exact, and widening only where every value fits.

use std::sync::Arc;

use mnemic_protocol::{DateOnly, DateTime, Decimal, Key, Object, PinnedReference, ResultSchema, TimeOnly, Uuid, Value};

use crate::error::{Error, Result};

/// A Rust type a value reads as. Each implementation takes the values that convert to it exactly: an integer type
/// takes every narrower integer, `f64` a `FLOAT32` and the integers of 32 bits and fewer, [`Decimal`] every integer,
/// and `Option<T>` NULL. Anything else, NULL into a type that cannot hold it included, is refused.
pub trait FromValue: Sized {
    /// The value as this type, or the refusal of one it cannot hold exactly.
    fn from_value(value: &Value) -> Result<Self>;
}

fn mismatch<T>(value: &Value, want: &str) -> Result<T> {
    if value.is_null() {
        return Err(Error::refused(format!("NULL does not read as {want}; read it as an Option<{want}>")));
    }
    let got = value.mql_type().map_or("NULL", |t| t.name());
    Err(Error::refused(format!("{got} does not read as {want}")))
}

impl FromValue for Value {
    fn from_value(value: &Value) -> Result<Self> {
        Ok(value.clone())
    }
}

impl<T: FromValue> FromValue for Option<T> {
    fn from_value(value: &Value) -> Result<Self> {
        if value.is_null() { Ok(None) } else { T::from_value(value).map(Some) }
    }
}

impl FromValue for bool {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::Bool(v) => Ok(*v),
            other => mismatch(other, "bool"),
        }
    }
}

macro_rules! integer {
    ($t:ty, $name:literal, $($variant:ident),*) => {
        impl FromValue for $t {
            fn from_value(value: &Value) -> Result<Self> {
                match value {
                    $(Value::$variant(v) => Ok(<$t>::from(*v)),)*
                    other => mismatch(other, $name),
                }
            }
        }
    };
}

integer!(i8, "i8", Int8);
integer!(i16, "i16", Int8, Int16);
integer!(i32, "i32", Int8, Int16, Int32);
integer!(i64, "i64", Int8, Int16, Int32, Int64);
integer!(i128, "i128", Int8, Int16, Int32, Int64);

impl FromValue for f32 {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::Float32(v) => Ok(*v),
            Value::Int8(v) => Ok(f32::from(*v)),
            Value::Int16(v) => Ok(f32::from(*v)),
            other => mismatch(other, "f32"),
        }
    }
}

impl FromValue for f64 {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::Float64(v) => Ok(*v),
            Value::Float32(v) => Ok(f64::from(*v)),
            Value::Int8(v) => Ok(f64::from(*v)),
            Value::Int16(v) => Ok(f64::from(*v)),
            Value::Int32(v) => Ok(f64::from(*v)),
            other => mismatch(other, "f64"),
        }
    }
}

impl FromValue for Decimal {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::Decimal(v) => Ok(*v),
            Value::Int8(v) => Ok(Decimal::from(*v)),
            Value::Int16(v) => Ok(Decimal::from(*v)),
            Value::Int32(v) => Ok(Decimal::from(*v)),
            Value::Int64(v) => Ok(Decimal::from(*v)),
            other => mismatch(other, "Decimal"),
        }
    }
}

macro_rules! exact {
    ($t:ty, $name:literal, $variant:ident) => {
        impl FromValue for $t {
            fn from_value(value: &Value) -> Result<Self> {
                match value {
                    Value::$variant(v) => Ok(v.clone()),
                    other => mismatch(other, $name),
                }
            }
        }
    };
}

exact!(Uuid, "Uuid", Guid);
exact!(DateTime, "DateTime", DateTime);
exact!(DateOnly, "DateOnly", DateOnly);
exact!(TimeOnly, "TimeOnly", TimeOnly);
exact!(String, "String", String);
exact!(Vec<f32>, "Vec<f32>", Vector);
exact!(Object, "Object", Object);
exact!(PinnedReference, "PinnedReference", Pinned);

impl FromValue for Vec<u8> {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::Bytes(v) => Ok(v.clone()),
            other => mismatch(other, "Vec<u8>"),
        }
    }
}

impl FromValue for Key {
    fn from_value(value: &Value) -> Result<Self> {
        Ok(match value {
            Value::Int8(v) => Key::Int8(*v),
            Value::Int16(v) => Key::Int16(*v),
            Value::Int32(v) => Key::Int32(*v),
            Value::Int64(v) => Key::Int64(*v),
            Value::Guid(v) => Key::Guid(*v),
            Value::String(v) => Key::String(v.clone()),
            Value::Bytes(v) => Key::Bytes(v.clone()),
            other => return mismatch(other, "Key"),
        })
    }
}

/// An `ARRAY`'s elements, each read as `T`; a `Vec<u8>` reads a `BYTES` value and a `Vec<f32>` a `VECTOR` instead.
/// No element is ever NULL, so a NULL element is refused whatever `T` is, and an `Option<Elements<T>>` reads NULL as
/// `None` and an empty array as an empty `Elements`.
pub struct Elements<T>(pub Vec<T>);

impl<T: FromValue> FromValue for Elements<T> {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::Array(items) => items.iter().map(element).collect::<Result<Vec<_>>>().map(Elements),
            other => mismatch(other, "array"),
        }
    }
}

/// An array's element read as `T`, refusing a NULL, which no array holds.
fn element<T: FromValue>(value: &Value) -> Result<T> {
    if value.is_null() {
        return Err(Error::refused(NULL_ELEMENT));
    }
    T::from_value(value)
}

/// The refusal of a NULL element, which the row decoder never produces and a `Value` built by hand may hold.
pub(crate) const NULL_ELEMENT: &str = "an ARRAY's element is never NULL";

/// Where a row's column is: its position, or its name compared exactly.
pub trait ColumnIndex {
    /// The column's position in a row of these names.
    fn position(&self, names: &[String]) -> Option<usize>;
    /// How the column is named in a refusal, after `the` or `no`: `column 2`, `column "Sku"`.
    fn describe(&self) -> String;
}

impl ColumnIndex for usize {
    fn position(&self, names: &[String]) -> Option<usize> {
        (*self < names.len()).then_some(*self)
    }

    fn describe(&self) -> String {
        format!("column {self}")
    }
}

impl ColumnIndex for &str {
    fn position(&self, names: &[String]) -> Option<usize> {
        names.iter().position(|n| n == self)
    }

    fn describe(&self) -> String {
        format!("column {self:?}")
    }
}

/// One row of a result: its columns in order, read by position or by name, and, for a row of a polymorphic
/// collection, the subtype's own fields its envelope carries.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    inner: mnemic_protocol::Row,
    schema: Arc<ResultSchema>,
}

impl Row {
    /// A row the protocol core decoded by `schema`, for a program that drives the core itself.
    #[must_use]
    pub fn new(inner: mnemic_protocol::Row, schema: Arc<ResultSchema>) -> Self {
        Self { inner, schema }
    }

    /// The number of columns.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Whether the row has no columns.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// The column names, in order.
    #[must_use]
    pub fn names(&self) -> &[String] {
        self.inner.names()
    }

    /// The values, in column order.
    #[must_use]
    pub fn values(&self) -> &[Value] {
        self.inner.values()
    }

    /// The value of a column, by position or by name.
    #[must_use]
    #[allow(clippy::needless_pass_by_value)]
    pub fn value(&self, column: impl ColumnIndex) -> Option<&Value> {
        column.position(self.names()).map(|i| &self.values()[i])
    }

    /// A column read as `T`, refusing a missing column and a value `T` cannot hold exactly.
    #[allow(clippy::needless_pass_by_value)]
    pub fn get<T: FromValue>(&self, column: impl ColumnIndex) -> Result<T> {
        self.get_at(&column)
    }

    fn get_at<T: FromValue>(&self, column: &impl ColumnIndex) -> Result<T> {
        let Some(at) = column.position(self.names()) else {
            return Err(Error::refused(format!("the row has no {}", column.describe())));
        };
        T::from_value(&self.values()[at])
            .map_err(|e| Error::refused(format!("the {}: {}", column.describe(), refusal_text(&e))))
    }

    /// Each column's name and value, in order.
    #[must_use = "an iterator does nothing until it is read"]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&str, &Value)> {
        self.inner.iter()
    }

    /// The subtype's own fields of a polymorphic collection's row; `None` for a row of any other result.
    #[must_use]
    pub fn extension(&self) -> Option<&Object> {
        self.inner.extension()
    }

    /// The schema the row was decoded by.
    #[must_use]
    pub fn schema(&self) -> &Arc<ResultSchema> {
        &self.schema
    }

    /// The row as the protocol core decoded it.
    #[must_use]
    pub fn into_inner(self) -> mnemic_protocol::Row {
        self.inner
    }
}

fn refusal_text(e: &Error) -> String {
    match e {
        Error::Refused(r) => r.message().to_owned(),
        other => other.to_string(),
    }
}
