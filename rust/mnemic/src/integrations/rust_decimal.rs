// SPDX-License-Identifier: Apache-2.0

//! `rust_decimal`: its `Decimal` holds a `DECIMAL`'s 96 bits, scale of 0 to 28 and sign, but drops the sign of a
//! zero, so every value binds and every value reads but a negative zero, which is refused.

use mnemic_protocol::{Decimal, Param, Value};

use crate::bind::ToParameter;
use crate::decode::FromValue;
use crate::error::{Error, Result};

impl ToParameter for rust_decimal::Decimal {
    fn to_parameter(&self) -> Result<Param> {
        let mantissa = self.mantissa().unsigned_abs();
        let scale = u8::try_from(self.scale()).map_err(|_| Error::refused("the decimal's scale lies above 28"))?;
        Ok(Param::Decimal(Decimal::new(mantissa, scale, self.is_sign_negative())?))
    }
}

impl FromValue for rust_decimal::Decimal {
    fn from_value(value: &Value) -> Result<Self> {
        let value = Decimal::from_value(value)?;
        if value.is_zero() && value.is_sign_negative() {
            return Err(Error::refused(format!(
                "{value} is a negative zero, which rust_decimal cannot hold; read it as a mnemic::Decimal"
            )));
        }
        let bytes = value.to_bytes();
        let word = |i: usize| u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
        Ok(rust_decimal::Decimal::from_parts(
            word(0),
            word(4),
            word(8),
            value.is_sign_negative(),
            u32::from(value.scale()),
        ))
    }
}
