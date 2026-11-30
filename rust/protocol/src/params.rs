// SPDX-License-Identifier: Apache-2.0

//! Parameter tags and the bytes each writes (`values.md#parameter-tags`).

use crate::error::{ProtocolError, ValueError};
use crate::reader::Reader;
use crate::schema::Type;
use crate::values::{DateOnly, DateTime, Decimal, Key, TimeOnly, Uuid};

/// The most components a `VECTOR` has.
pub const MAX_VECTOR_DIMENSIONS: usize = 32_768;

/// A parameter's type tag, which also types a change notification's key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Tag {
    /// NULL, with no value bytes.
    Null = 0,
    /// `STRING`.
    String = 1,
    /// `INT32`.
    Int32 = 2,
    /// `INT64`.
    Int64 = 3,
    /// `FLOAT64`.
    Float64 = 4,
    /// `BOOL`.
    Bool = 5,
    /// `GUID`.
    Guid = 6,
    /// `DATETIME`.
    DateTime = 7,
    /// `BYTES`.
    Bytes = 8,
    /// `DATEONLY`.
    DateOnly = 9,
    /// `TIMEONLY`.
    TimeOnly = 10,
    /// `DECIMAL`.
    Decimal = 11,
    /// `INT8`.
    Int8 = 12,
    /// `INT16`.
    Int16 = 13,
    /// `VECTOR`.
    Vector = 14,
}

impl Tag {
    /// The tag a byte names, or `None` for a byte above 14.
    #[must_use]
    pub const fn from_byte(byte: u8) -> Option<Self> {
        Some(match byte {
            0 => Self::Null,
            1 => Self::String,
            2 => Self::Int32,
            3 => Self::Int64,
            4 => Self::Float64,
            5 => Self::Bool,
            6 => Self::Guid,
            7 => Self::DateTime,
            8 => Self::Bytes,
            9 => Self::DateOnly,
            10 => Self::TimeOnly,
            11 => Self::Decimal,
            12 => Self::Int8,
            13 => Self::Int16,
            14 => Self::Vector,
            _ => return None,
        })
    }

    /// The tag's byte.
    #[must_use]
    pub const fn as_byte(self) -> u8 {
        self as u8
    }

    /// The MQL type the tag gives its parameter; NULL has none.
    #[must_use]
    pub const fn mql_type(self) -> Option<Type> {
        Some(match self {
            Self::Null => return None,
            Self::String => Type::String,
            Self::Int32 => Type::Int32,
            Self::Int64 => Type::Int64,
            Self::Float64 => Type::Float64,
            Self::Bool => Type::Bool,
            Self::Guid => Type::Guid,
            Self::DateTime => Type::DateTime,
            Self::Bytes => Type::Bytes,
            Self::DateOnly => Type::DateOnly,
            Self::TimeOnly => Type::TimeOnly,
            Self::Decimal => Type::Decimal,
            Self::Int8 => Type::Int8,
            Self::Int16 => Type::Int16,
            Self::Vector => Type::Vector,
        })
    }
}

/// A parameter's value: exactly the values a tag carries. A `FLOAT32` travels as the `FLOAT64` holding the same
/// value, and objects, arrays and pins as MQL text with parameters for their scalars, so neither has a variant.
#[derive(Clone, Debug, PartialEq)]
pub enum Param {
    /// NULL.
    Null,
    /// `STRING`.
    String(String),
    /// `INT32`.
    Int32(i32),
    /// `INT64`.
    Int64(i64),
    /// `FLOAT64`, its bits sent as they are.
    Float64(f64),
    /// `BOOL`.
    Bool(bool),
    /// `GUID`.
    Guid(Uuid),
    /// `DATETIME`.
    DateTime(DateTime),
    /// `BYTES`.
    Bytes(Vec<u8>),
    /// `DATEONLY`.
    DateOnly(DateOnly),
    /// `TIMEONLY`.
    TimeOnly(TimeOnly),
    /// `DECIMAL`.
    Decimal(Decimal),
    /// `INT8`.
    Int8(i8),
    /// `INT16`.
    Int16(i16),
    /// `VECTOR`: 1 to 32,768 finite components.
    Vector(Vec<f32>),
}

/// Refuses a vector the protocol cannot carry: empty, longer than 32,768 or with a NaN or infinite component.
pub fn check_vector(components: &[f32]) -> Result<(), ValueError> {
    if components.is_empty() || components.len() > MAX_VECTOR_DIMENSIONS {
        return Err(ValueError::new(format!("a VECTOR has 1 to 32,768 components, not {}", components.len())));
    }
    if let Some(i) = components.iter().position(|c| !c.is_finite()) {
        return Err(ValueError::new(format!(
            "a VECTOR's components are finite, but component {i} is {}",
            components[i]
        )));
    }
    Ok(())
}

fn length_i32(n: usize, what: &str) -> Result<[u8; 4], ValueError> {
    i32::try_from(n)
        .map(i32::to_le_bytes)
        .map_err(|_| ValueError::new(format!("{what} of {n} bytes is longer than its 32-bit length holds")))
}

impl Param {
    /// The tag this value travels with.
    #[must_use]
    pub fn tag(&self) -> Tag {
        match self {
            Self::Null => Tag::Null,
            Self::String(_) => Tag::String,
            Self::Int32(_) => Tag::Int32,
            Self::Int64(_) => Tag::Int64,
            Self::Float64(_) => Tag::Float64,
            Self::Bool(_) => Tag::Bool,
            Self::Guid(_) => Tag::Guid,
            Self::DateTime(_) => Tag::DateTime,
            Self::Bytes(_) => Tag::Bytes,
            Self::DateOnly(_) => Tag::DateOnly,
            Self::TimeOnly(_) => Tag::TimeOnly,
            Self::Decimal(_) => Tag::Decimal,
            Self::Int8(_) => Tag::Int8,
            Self::Int16(_) => Tag::Int16,
            Self::Vector(_) => Tag::Vector,
        }
    }

    /// Appends the tag and the value's bytes, refusing a value outside its tag's domain.
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<(), ValueError> {
        out.push(self.tag().as_byte());
        match self {
            Self::Null => {}
            Self::String(text) => {
                out.extend_from_slice(&length_i32(text.len(), "a STRING")?);
                out.extend_from_slice(text.as_bytes());
            }
            Self::Int32(v) => out.extend_from_slice(&v.to_le_bytes()),
            Self::Int64(v) => out.extend_from_slice(&v.to_le_bytes()),
            Self::Float64(v) => out.extend_from_slice(&v.to_bits().to_le_bytes()),
            Self::Bool(v) => out.push(u8::from(*v)),
            Self::Guid(v) => out.extend_from_slice(v.as_bytes()),
            Self::DateTime(v) => {
                out.extend_from_slice(&v.utc_ticks().to_le_bytes());
                out.extend_from_slice(&v.offset_minutes().to_le_bytes());
            }
            Self::Bytes(bytes) => {
                out.extend_from_slice(&length_i32(bytes.len(), "a BYTES value")?);
                out.extend_from_slice(bytes);
            }
            Self::DateOnly(v) => out.extend_from_slice(&v.day_number().to_le_bytes()),
            Self::TimeOnly(v) => out.extend_from_slice(&v.ticks().to_le_bytes()),
            Self::Decimal(v) => out.extend_from_slice(&v.to_bytes()),
            Self::Int8(v) => out.extend_from_slice(&v.to_le_bytes()),
            Self::Int16(v) => out.extend_from_slice(&v.to_le_bytes()),
            Self::Vector(components) => {
                check_vector(components)?;
                out.extend_from_slice(&length_i32(components.len(), "a VECTOR")?);
                for c in components {
                    out.extend_from_slice(&c.to_bits().to_le_bytes());
                }
            }
        }
        Ok(())
    }

    /// Decodes the value bytes a tag byte names from the start of `bytes`, returning the value and how many bytes it
    /// took, and refusing what the tag's domain does not hold.
    pub fn decode(tag: u8, bytes: &[u8]) -> Result<(Self, usize), ProtocolError> {
        let mut r = Reader::new(bytes, "a parameter value");
        let value = decode_tagged(&mut r, tag)?;
        Ok((value, r.position()))
    }
}

pub(crate) fn decode_tagged(r: &mut Reader<'_>, tag: u8) -> Result<Param, ProtocolError> {
    let Some(tag) = Tag::from_byte(tag) else {
        return Err(r.fail(format_args!("the tag {tag} names no type")));
    };
    let bad = |r: &Reader<'_>, e: ValueError| r.fail(e.message());
    Ok(match tag {
        Tag::Null => Param::Null,
        Tag::String => {
            let n = r.length_i32("a STRING's length")?;
            Param::String(r.text(n, "a STRING")?.to_owned())
        }
        Tag::Int32 => Param::Int32(r.i32("an INT32")?),
        Tag::Int64 => Param::Int64(r.i64("an INT64")?),
        Tag::Float64 => Param::Float64(f64::from_bits(u64::from_le_bytes(r.i64("a FLOAT64")?.to_le_bytes()))),
        Tag::Bool => match r.u8("a BOOL")? {
            0 => Param::Bool(false),
            1 => Param::Bool(true),
            v => return Err(r.fail(format_args!("a BOOL is {v}, not 0 or 1"))),
        },
        Tag::Guid => Param::Guid(r.guid("a GUID")?),
        Tag::DateTime => {
            let ticks = r.i64("a DATETIME's instant")?;
            let offset = r.i16("a DATETIME's offset")?;
            Param::DateTime(DateTime::new(ticks, offset).map_err(|e| bad(r, e))?)
        }
        Tag::Bytes => {
            let n = r.length_i32("a BYTES value's length")?;
            Param::Bytes(r.take(n, "a BYTES value")?.to_vec())
        }
        Tag::DateOnly => Param::DateOnly(DateOnly::from_day_number(r.i32("a DATEONLY")?).map_err(|e| bad(r, e))?),
        Tag::TimeOnly => Param::TimeOnly(TimeOnly::from_ticks(r.i64("a TIMEONLY")?).map_err(|e| bad(r, e))?),
        Tag::Decimal => {
            let bytes: [u8; 16] = r.take(16, "a DECIMAL")?.try_into().map_err(|_| r.fail("a DECIMAL is cut short"))?;
            Param::Decimal(Decimal::from_bytes(&bytes).map_err(|e| bad(r, e))?)
        }
        Tag::Int8 => Param::Int8(i8::from_le_bytes([r.u8("an INT8")?])),
        Tag::Int16 => Param::Int16(r.i16("an INT16")?),
        Tag::Vector => {
            let n = r.i32("a VECTOR's dimension")?;
            let n = usize::try_from(n)
                .ok()
                .filter(|n| (1..=MAX_VECTOR_DIMENSIONS).contains(n))
                .ok_or_else(|| r.fail(format_args!("a VECTOR has {n} components, outside 1 to 32,768")))?;
            let bytes = r.take(4 * n, "a VECTOR's components")?;
            let components = decode_components(bytes).map_err(|e| r.fail(e))?;
            Param::Vector(components)
        }
    })
}

/// The finite binary32 components of a vector's bytes.
pub(crate) fn decode_components(bytes: &[u8]) -> Result<Vec<f32>, String> {
    let (components, _) = bytes.as_chunks::<4>();
    components
        .iter()
        .map(|c| {
            let v = f32::from_bits(u32::from_le_bytes(*c));
            if v.is_finite() { Ok(v) } else { Err(format!("a VECTOR component is {v}, which is not finite")) }
        })
        .collect()
}

/// A document key: a key type's tag, then that tag's encoding (`push.md#document-keys`).
pub(crate) fn decode_key(r: &mut Reader<'_>, what: &str) -> Result<Key, ProtocolError> {
    let tag = r.u8(what)?;
    if !matches!(
        Tag::from_byte(tag),
        Some(Tag::Int8 | Tag::Int16 | Tag::Int32 | Tag::Int64 | Tag::Guid | Tag::String | Tag::Bytes)
    ) {
        return Err(r.fail(format_args!("{what} has the tag {tag}, which names no primary-key type")));
    }
    Ok(match decode_tagged(r, tag)? {
        Param::Int8(v) => Key::Int8(v),
        Param::Int16(v) => Key::Int16(v),
        Param::Int32(v) => Key::Int32(v),
        Param::Int64(v) => Key::Int64(v),
        Param::Guid(v) => Key::Guid(v),
        Param::String(v) => Key::String(v),
        Param::Bytes(v) => Key::Bytes(v),
        _ => return Err(r.fail(format_args!("{what} is of no primary-key type"))),
    })
}

/// One named value of a statement, its name written without the `@`.
#[derive(Clone, Debug, PartialEq)]
pub struct Parameter {
    /// The name, 0 to 255 bytes of UTF-8, compared exactly.
    pub name: String,
    /// The value.
    pub value: Param,
}

impl Parameter {
    /// The parameter `name` of `value`.
    #[must_use]
    pub fn new(name: impl Into<String>, value: Param) -> Self {
        Self { name: name.into(), value }
    }
}
