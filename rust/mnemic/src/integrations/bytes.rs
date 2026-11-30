// SPDX-License-Identifier: Apache-2.0

//! `bytes`: `Bytes` and `BytesMut` are `BYTES`.

use mnemic_protocol::{Param, Value};

use crate::bind::ToParameter;
use crate::decode::FromValue;
use crate::error::Result;

impl ToParameter for bytes::Bytes {
    fn to_parameter(&self) -> Result<Param> {
        Ok(Param::Bytes(self.to_vec()))
    }
}

impl ToParameter for bytes::BytesMut {
    fn to_parameter(&self) -> Result<Param> {
        Ok(Param::Bytes(self.to_vec()))
    }
}

impl FromValue for bytes::Bytes {
    fn from_value(value: &Value) -> Result<Self> {
        Vec::<u8>::from_value(value).map(bytes::Bytes::from)
    }
}
