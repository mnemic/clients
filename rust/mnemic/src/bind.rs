// SPDX-License-Identifier: Apache-2.0

//! The binding rules: a Rust type decides a parameter's tag, never its value.

use std::borrow::Cow;
use std::rc::Rc;
use std::sync::Arc;

use mnemic_protocol::{DateOnly, DateTime, Decimal, Param, TimeOnly, Uuid, check_vector};

use crate::error::{Error, Result};

/// A value that binds as a statement's parameter. The Rust type decides the tag, never the value:
///
/// | Rust | Binds as |
/// |---|---|
/// | `None`, [`Null`] | NULL |
/// | `bool` | `BOOL` |
/// | `i8`, `i16`, `i32`, `i64` | `INT8`, `INT16`, `INT32`, `INT64` |
/// | `isize` | `INT64` |
/// | `u8`, `u16`, `u32` | `INT16`, `INT32`, `INT64`: the smallest signed type that holds every value |
/// | `u64`, `usize`, `u128`, `i128` | `DECIMAL` of scale 0; a 128-bit value of 2^96 or more in magnitude is refused |
/// | `f32` | `FLOAT64` holding the same value exactly, since no tag carries a `FLOAT32` |
/// | `f64` | `FLOAT64`, its bits as they are |
/// | `str`, `String` | `STRING` |
/// | `[u8]`, `Vec<u8>` | `BYTES` |
/// | `[f32]`, `Vec<f32>`, `[f32; N]` | `VECTOR`; empty, longer than 32,768 or with a NaN or an infinity is refused |
/// | [`Decimal`], [`Uuid`], [`DateTime`], [`DateOnly`], [`TimeOnly`] | `DECIMAL`, `GUID`, `DATETIME`, `DATEONLY`, `TIMEONLY` |
/// | `Some(value)`, `&value`, `Box`, `Rc`, `Arc`, `Cow` | as the value |
///
/// The `jiff`, `time`, `uuid`, `rust_decimal` and `bytes` features add their types, each refusing a value the
/// protocol cannot carry exactly. Nothing else binds: an `OBJECT`, an `ARRAY` or a pinned reference is MQL text with
/// parameters for its scalars, and a `char` or a `[u8; 16]` has no one meaning to bind by.
pub trait ToParameter {
    /// The parameter's value, or the refusal of one its tag cannot carry.
    fn to_parameter(&self) -> Result<Param>;
}

/// NULL, untyped, as the NULL tag carries it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Null;

impl ToParameter for Null {
    fn to_parameter(&self) -> Result<Param> {
        Ok(Param::Null)
    }
}

impl<T: ToParameter> ToParameter for Option<T> {
    fn to_parameter(&self) -> Result<Param> {
        self.as_ref().map_or(Ok(Param::Null), ToParameter::to_parameter)
    }
}

impl<T: ToParameter + ?Sized> ToParameter for &T {
    fn to_parameter(&self) -> Result<Param> {
        (**self).to_parameter()
    }
}

impl<T: ToParameter + ?Sized> ToParameter for &mut T {
    fn to_parameter(&self) -> Result<Param> {
        (**self).to_parameter()
    }
}

impl<T: ToParameter + ?Sized> ToParameter for Box<T> {
    fn to_parameter(&self) -> Result<Param> {
        (**self).to_parameter()
    }
}

impl<T: ToParameter + ?Sized> ToParameter for Rc<T> {
    fn to_parameter(&self) -> Result<Param> {
        (**self).to_parameter()
    }
}

impl<T: ToParameter + ?Sized> ToParameter for Arc<T> {
    fn to_parameter(&self) -> Result<Param> {
        (**self).to_parameter()
    }
}

impl<T: ToParameter + ToOwned + ?Sized> ToParameter for Cow<'_, T> {
    fn to_parameter(&self) -> Result<Param> {
        self.as_ref().to_parameter()
    }
}

macro_rules! bind_as {
    ($($t:ty => $variant:ident ($convert:expr)),* $(,)?) => {$(
        impl ToParameter for $t {
            fn to_parameter(&self) -> Result<Param> {
                #[allow(clippy::redundant_closure_call)]
                Ok(Param::$variant(($convert)(*self)))
            }
        }
    )*};
}

bind_as! {
    bool => Bool(|v| v),
    i8 => Int8(|v| v),
    i16 => Int16(|v| v),
    i32 => Int32(|v| v),
    i64 => Int64(|v| v),
    u8 => Int16(i16::from),
    u16 => Int32(i32::from),
    u32 => Int64(i64::from),
    u64 => Decimal(Decimal::from),
    f32 => Float64(f64::from),
    f64 => Float64(|v| v),
    Decimal => Decimal(|v| v),
    Uuid => Guid(|v| v),
    DateTime => DateTime(|v| v),
    DateOnly => DateOnly(|v| v),
    TimeOnly => TimeOnly(|v| v),
}

impl ToParameter for isize {
    fn to_parameter(&self) -> Result<Param> {
        // An isize is at most 64 bits wide on every platform Rust supports.
        i64::try_from(*self).map(Param::Int64).map_err(|_| Error::refused("an isize wider than 64 bits"))
    }
}

impl ToParameter for usize {
    fn to_parameter(&self) -> Result<Param> {
        let value = u64::try_from(*self).map_err(|_| Error::refused("a usize wider than 64 bits"))?;
        Ok(Param::Decimal(Decimal::from(value)))
    }
}

impl ToParameter for u128 {
    fn to_parameter(&self) -> Result<Param> {
        Ok(Param::Decimal(Decimal::try_from(*self)?))
    }
}

impl ToParameter for i128 {
    fn to_parameter(&self) -> Result<Param> {
        Ok(Param::Decimal(Decimal::try_from(*self)?))
    }
}

impl ToParameter for str {
    fn to_parameter(&self) -> Result<Param> {
        Ok(Param::String(self.to_owned()))
    }
}

impl ToParameter for String {
    fn to_parameter(&self) -> Result<Param> {
        Ok(Param::String(self.clone()))
    }
}

impl ToParameter for [u8] {
    fn to_parameter(&self) -> Result<Param> {
        Ok(Param::Bytes(self.to_vec()))
    }
}

impl ToParameter for Vec<u8> {
    fn to_parameter(&self) -> Result<Param> {
        Ok(Param::Bytes(self.clone()))
    }
}

impl ToParameter for [f32] {
    fn to_parameter(&self) -> Result<Param> {
        check_vector(self)?;
        Ok(Param::Vector(self.to_vec()))
    }
}

impl ToParameter for Vec<f32> {
    fn to_parameter(&self) -> Result<Param> {
        self.as_slice().to_parameter()
    }
}

impl<const N: usize> ToParameter for [f32; N] {
    fn to_parameter(&self) -> Result<Param> {
        self.as_slice().to_parameter()
    }
}

impl ToParameter for Param {
    fn to_parameter(&self) -> Result<Param> {
        if let Param::Vector(components) = self {
            check_vector(components)?;
        }
        Ok(self.clone())
    }
}
