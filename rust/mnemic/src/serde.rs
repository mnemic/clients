// SPDX-License-Identifier: Apache-2.0

//! `serde`: a [`Row`] deserializes into any `Deserialize` type, as a map of its columns or a sequence of its values,
//! and a [`Value`] by [`from_value`], through the same exact values every reading takes. Integers are handed over as
//! their own width, so a type narrower than a value refuses it; a `FLOAT32` as itself; and a `DECIMAL`, a `DATETIME`,
//! a `DATEONLY`, a `TIMEONLY` and a `GUID` as their exact text, so a string or the client's own type, through
//! [`parsed`], holds them, while a binary float, which cannot, refuses them. A float type refuses an integer or a
//! `FLOAT64` it cannot hold exactly. `BYTES` are bytes, `VECTOR` and `ARRAY` sequences, an `ARRAY`'s elements never
//! NULL, `OBJECT` a map of its fields, a pinned reference a map of its `key` and its `revision`, and NULL `None` or
//! `()`, never an empty sequence.

use std::fmt;
use std::str::FromStr;

use ::serde::de::{
    self, DeserializeSeed, Deserializer, EnumAccess, IntoDeserializer, MapAccess, SeqAccess, VariantAccess, Visitor,
};
use ::serde::{Deserialize, forward_to_deserialize_any};
use mnemic_protocol::{Key, Value};

use crate::decode::Row;
use crate::error::{Error, Result};

/// A failure to deserialize, which becomes a refusal.
#[derive(Debug)]
struct Failure(String);

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Failure {}

impl de::Error for Failure {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self(message.to_string())
    }
}

fn refused(failure: Failure) -> Error {
    Error::refused(failure.0)
}

impl Row {
    /// The row as `T`: a struct or a map by the columns' names, compared as written, or a tuple or a sequence by
    /// their order.
    pub fn deserialize<'de, T: Deserialize<'de>>(&'de self) -> Result<T> {
        T::deserialize(RowDeserializer(self)).map_err(refused)
    }
}

/// A value as `T`.
pub fn from_value<'de, T: Deserialize<'de>>(value: &'de Value) -> Result<T> {
    T::deserialize(ValueDeserializer(value)).map_err(refused)
}

/// Reads a field whose text is the exact form of the client's own type, a `Decimal`, a `DateTime`, a `DateOnly`, a
/// `TimeOnly` or a `Uuid`, for `#[serde(deserialize_with = "mnemic::serde::parsed")]`.
pub fn parsed<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: FromStr,
    T::Err: fmt::Display,
{
    let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
    text.parse().map_err(de::Error::custom)
}

/// [`parsed`] of a field that may be NULL, for `#[serde(deserialize_with = "mnemic::serde::parsed_option")]`.
pub fn parsed_option<'de, D, T>(deserializer: D) -> std::result::Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: FromStr,
    T::Err: fmt::Display,
{
    let text = <Option<std::borrow::Cow<'de, str>>>::deserialize(deserializer)?;
    text.map(|t| t.parse().map_err(de::Error::custom)).transpose()
}

struct RowDeserializer<'de>(&'de Row);

impl<'de> RowDeserializer<'de> {
    fn entries(&self) -> Vec<(&'de str, &'de Value)> {
        let row = self.0;
        let mut entries: Vec<(&str, &Value)> = row.names().iter().map(String::as_str).zip(row.values()).collect();
        if let Some(extension) = row.extension() {
            entries.extend(extension.names().iter().map(String::as_str).zip(extension.values()));
        }
        entries
    }
}

impl<'de> Deserializer<'de> for RowDeserializer<'de> {
    type Error = Failure;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> std::result::Result<V::Value, Failure> {
        visitor.visit_map(Entries { entries: self.entries().into_iter(), pending: None })
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> std::result::Result<V::Value, Failure> {
        let values: Vec<&Value> = self.entries().into_iter().map(|(_, v)| v).collect();
        visitor.visit_seq(Values(values.into_iter()))
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, _len: usize, visitor: V) -> std::result::Result<V::Value, Failure> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> std::result::Result<V::Value, Failure> {
        self.deserialize_seq(visitor)
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option unit unit_struct
        newtype_struct map struct enum identifier ignored_any
    }
}

/// An object's or a row's fields, as a map.
struct Entries<'de, I: Iterator<Item = (&'de str, &'de Value)>> {
    entries: I,
    pending: Option<&'de Value>,
}

impl<'de, I: Iterator<Item = (&'de str, &'de Value)>> MapAccess<'de> for Entries<'de, I> {
    type Error = Failure;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> std::result::Result<Option<K::Value>, Failure> {
        match self.entries.next() {
            Some((name, value)) => {
                self.pending = Some(value);
                seed.deserialize(name.into_deserializer()).map(Some)
            }
            None => Ok(None),
        }
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> std::result::Result<V::Value, Failure> {
        let value = self.pending.take().ok_or_else(|| Failure("a map's value was asked for before its key".into()))?;
        seed.deserialize(ValueDeserializer(value))
    }
}

/// A row's values, as a sequence.
struct Values<'de, I: Iterator<Item = &'de Value>>(I);

impl<'de, I: Iterator<Item = &'de Value>> SeqAccess<'de> for Values<'de, I> {
    type Error = Failure;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> std::result::Result<Option<T::Value>, Failure> {
        self.0.next().map(|value| seed.deserialize(ValueDeserializer(value))).transpose()
    }
}

/// An array's elements, as a sequence. No element is ever NULL, so a NULL element is refused, whatever type it would
/// fill, an `Option` included.
struct ArrayElements<'de>(std::slice::Iter<'de, Value>);

impl<'de> SeqAccess<'de> for ArrayElements<'de> {
    type Error = Failure;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> std::result::Result<Option<T::Value>, Failure> {
        match self.0.next() {
            Some(Value::Null) => Err(Failure(crate::decode::NULL_ELEMENT.to_owned())),
            Some(value) => seed.deserialize(ValueDeserializer(value)).map(Some),
            None => Ok(None),
        }
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.0.len())
    }
}

/// A `VECTOR`'s components, as a sequence of `f32`.
struct Components<I: Iterator<Item = f32>>(I);

impl<'de, I: Iterator<Item = f32>> SeqAccess<'de> for Components<I> {
    type Error = Failure;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> std::result::Result<Option<T::Value>, Failure> {
        self.0.next().map(|c| seed.deserialize(c.into_deserializer())).transpose()
    }
}

struct ValueDeserializer<'de>(&'de Value);

/// The largest integer every smaller one of which a binary float of `bits` mantissa bits holds exactly.
fn exact_in(v: i64, bits: u32) -> bool {
    v.unsigned_abs() <= 1u64 << bits
}

fn kind(value: &Value) -> &'static str {
    value.mql_type().map_or("NULL", |t| t.name())
}

impl<'de> Deserializer<'de> for ValueDeserializer<'de> {
    type Error = Failure;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> std::result::Result<V::Value, Failure> {
        match self.0 {
            Value::Null => visitor.visit_none(),
            Value::Bool(v) => visitor.visit_bool(*v),
            Value::Int8(v) => visitor.visit_i8(*v),
            Value::Int16(v) => visitor.visit_i16(*v),
            Value::Int32(v) => visitor.visit_i32(*v),
            Value::Int64(v) => visitor.visit_i64(*v),
            Value::Float32(v) => visitor.visit_f32(*v),
            Value::Float64(v) => visitor.visit_f64(*v),
            Value::Decimal(v) => visitor.visit_string(v.to_string()),
            Value::Guid(v) => visitor.visit_string(v.to_string()),
            Value::DateTime(v) => visitor.visit_string(v.to_string()),
            Value::DateOnly(v) => visitor.visit_string(v.to_string()),
            Value::TimeOnly(v) => visitor.visit_string(v.to_string()),
            Value::String(v) => visitor.visit_borrowed_str(v),
            Value::Bytes(v) => visitor.visit_borrowed_bytes(v),
            Value::Vector(v) => visitor.visit_seq(Components(v.iter().copied())),
            Value::Array(items) => visitor.visit_seq(ArrayElements(items.iter())),
            Value::Object(object) => visitor.visit_map(Entries {
                entries: object.names().iter().map(String::as_str).zip(object.values()),
                pending: None,
            }),
            Value::Pinned(pinned) => {
                visitor.visit_map(Pinned { key: Some(pinned.key()), revision: Some(pinned.revision()) })
            }
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> std::result::Result<V::Value, Failure> {
        if self.0.is_null() { visitor.visit_none() } else { visitor.visit_some(self) }
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> std::result::Result<V::Value, Failure> {
        if self.0.is_null() { visitor.visit_unit() } else { self.deserialize_any(visitor) }
    }

    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> std::result::Result<V::Value, Failure> {
        match self.0 {
            Value::Float64(v) => visitor.visit_f64(*v),
            Value::Float32(v) => visitor.visit_f64(f64::from(*v)),
            Value::Int8(v) => visitor.visit_f64(f64::from(*v)),
            Value::Int16(v) => visitor.visit_f64(f64::from(*v)),
            Value::Int32(v) => visitor.visit_f64(f64::from(*v)),
            #[allow(clippy::cast_precision_loss)]
            Value::Int64(v) if exact_in(*v, 53) => visitor.visit_f64(*v as f64),
            Value::Int64(_) | Value::Decimal(_) => Err(Failure(format!(
                "{} does not read as an f64 exactly; read it as a wider or exact type",
                kind(self.0)
            ))),
            _ => self.deserialize_any(visitor),
        }
    }

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> std::result::Result<V::Value, Failure> {
        match self.0 {
            Value::Float32(v) => visitor.visit_f32(*v),
            // A FLOAT64 that round-trips through f32 bit for bit, a NaN included, is held exactly.
            #[allow(clippy::cast_possible_truncation)]
            Value::Float64(v) if f64::from(*v as f32).to_bits() == v.to_bits() || v.is_nan() => {
                visitor.visit_f32(*v as f32)
            }
            Value::Int8(v) => visitor.visit_f32(f32::from(*v)),
            Value::Int16(v) => visitor.visit_f32(f32::from(*v)),
            #[allow(clippy::cast_precision_loss)]
            Value::Int32(v) if exact_in(i64::from(*v), 24) => visitor.visit_f32(*v as f32),
            #[allow(clippy::cast_precision_loss)]
            Value::Int64(v) if exact_in(*v, 24) => visitor.visit_f32(*v as f32),
            Value::Float64(_) | Value::Int32(_) | Value::Int64(_) | Value::Decimal(_) => Err(Failure(format!(
                "{} does not read as an f32 exactly; read it as a wider or exact type",
                kind(self.0)
            ))),
            _ => self.deserialize_any(visitor),
        }
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> std::result::Result<V::Value, Failure> {
        match self.0 {
            Value::String(text) => visitor.visit_enum(Unit(text)),
            _ => self.deserialize_any(visitor),
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> std::result::Result<V::Value, Failure> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> std::result::Result<V::Value, Failure> {
        visitor.visit_unit()
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 char str string bytes byte_buf unit_struct seq tuple
        tuple_struct map struct identifier
    }
}

/// A unit variant named by a `STRING`.
struct Unit<'de>(&'de str);

impl<'de> EnumAccess<'de> for Unit<'de> {
    type Error = Failure;
    type Variant = Self;

    fn variant_seed<V: DeserializeSeed<'de>>(self, seed: V) -> std::result::Result<(V::Value, Self), Failure> {
        let variant = seed.deserialize(self.0.into_deserializer())?;
        Ok((variant, self))
    }
}

impl<'de> VariantAccess<'de> for Unit<'de> {
    type Error = Failure;

    fn unit_variant(self) -> std::result::Result<(), Failure> {
        Ok(())
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, _seed: T) -> std::result::Result<T::Value, Failure> {
        Err(Failure(format!("the STRING {:?} names a unit variant, which holds nothing", self.0)))
    }

    fn tuple_variant<V: Visitor<'de>>(self, _len: usize, _visitor: V) -> std::result::Result<V::Value, Failure> {
        Err(Failure(format!("the STRING {:?} names a unit variant, which holds nothing", self.0)))
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        _visitor: V,
    ) -> std::result::Result<V::Value, Failure> {
        Err(Failure(format!("the STRING {:?} names a unit variant, which holds nothing", self.0)))
    }
}

/// A pinned reference, as a map of its `key` and its `revision`.
struct Pinned<'de> {
    key: Option<&'de Key>,
    revision: Option<i64>,
}

impl<'de> MapAccess<'de> for Pinned<'de> {
    type Error = Failure;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> std::result::Result<Option<K::Value>, Failure> {
        let name = if self.key.is_some() {
            "key"
        } else if self.revision.is_some() {
            "revision"
        } else {
            return Ok(None);
        };
        seed.deserialize(name.into_deserializer()).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> std::result::Result<V::Value, Failure> {
        if let Some(key) = self.key.take() {
            return seed.deserialize(KeyDeserializer(key));
        }
        let revision = self.revision.take().ok_or_else(|| Failure("a pinned reference has no more fields".into()))?;
        seed.deserialize(revision.into_deserializer())
    }
}

/// A document key, as its own value.
struct KeyDeserializer<'de>(&'de Key);

impl<'de> Deserializer<'de> for KeyDeserializer<'de> {
    type Error = Failure;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> std::result::Result<V::Value, Failure> {
        match self.0 {
            Key::Int8(v) => visitor.visit_i8(*v),
            Key::Int16(v) => visitor.visit_i16(*v),
            Key::Int32(v) => visitor.visit_i32(*v),
            Key::Int64(v) => visitor.visit_i64(*v),
            Key::Guid(v) => visitor.visit_string(v.to_string()),
            Key::String(v) => visitor.visit_borrowed_str(v),
            Key::Bytes(v) => visitor.visit_borrowed_bytes(v),
        }
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option unit unit_struct
        newtype_struct seq tuple tuple_struct map struct enum identifier ignored_any
    }
}
