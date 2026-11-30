// SPDX-License-Identifier: Apache-2.0

//! `uuid`: `uuid::Uuid` is `GUID`, its RFC 9562 bytes unchanged.

use mnemic_protocol::{Param, Uuid, Value};

use crate::bind::ToParameter;
use crate::decode::FromValue;
use crate::error::Result;

impl ToParameter for uuid::Uuid {
    fn to_parameter(&self) -> Result<Param> {
        Ok(Param::Guid(Uuid::from_bytes(*self.as_bytes())))
    }
}

impl FromValue for uuid::Uuid {
    fn from_value(value: &Value) -> Result<Self> {
        Ok(uuid::Uuid::from_bytes(Uuid::from_value(value)?.into_bytes()))
    }
}
