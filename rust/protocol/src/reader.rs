// SPDX-License-Identifier: Apache-2.0

//! A bounds-checked cursor over one frame body: a read past the end, text that is not strict UTF-8, or a byte left at
//! the end is malformed.

use crate::error::ProtocolError;
use crate::values::Uuid;

pub(crate) type Result<T> = std::result::Result<T, ProtocolError>;

pub(crate) struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    what: &'static str,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(data: &'a [u8], what: &'static str) -> Self {
        Self { data, pos: 0, what }
    }

    /// The body fault `message` of what this reader reads.
    pub(crate) fn fail(&self, message: impl std::fmt::Display) -> ProtocolError {
        ProtocolError::body(format!("{}: {message}", self.what))
    }

    pub(crate) fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    pub(crate) fn position(&self) -> usize {
        self.pos
    }

    pub(crate) fn take(&mut self, n: usize, field: &str) -> Result<&'a [u8]> {
        if self.remaining() < n {
            return Err(self.fail(format_args!("{field} runs past the end of its body")));
        }
        let bytes = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(bytes)
    }

    pub(crate) fn array<const N: usize>(&mut self, field: &str) -> Result<[u8; N]> {
        let bytes = self.take(N, field)?;
        let mut out = [0; N];
        out.copy_from_slice(bytes);
        Ok(out)
    }

    pub(crate) fn u8(&mut self, field: &str) -> Result<u8> {
        Ok(self.take(1, field)?[0])
    }

    /// A one-byte marker, exactly 0 or 1.
    pub(crate) fn marker(&mut self, field: &str) -> Result<bool> {
        match self.u8(field)? {
            0 => Ok(false),
            1 => Ok(true),
            v => Err(self.fail(format_args!("{field} is {v}, but a marker is 0 or 1"))),
        }
    }

    pub(crate) fn u16(&mut self, field: &str) -> Result<u16> {
        Ok(u16::from_le_bytes(self.array(field)?))
    }

    pub(crate) fn i16(&mut self, field: &str) -> Result<i16> {
        Ok(i16::from_le_bytes(self.array(field)?))
    }

    pub(crate) fn u32(&mut self, field: &str) -> Result<u32> {
        Ok(u32::from_le_bytes(self.array(field)?))
    }

    pub(crate) fn i32(&mut self, field: &str) -> Result<i32> {
        Ok(i32::from_le_bytes(self.array(field)?))
    }

    pub(crate) fn i64(&mut self, field: &str) -> Result<i64> {
        Ok(i64::from_le_bytes(self.array(field)?))
    }

    pub(crate) fn guid(&mut self, field: &str) -> Result<Uuid> {
        Ok(Uuid::from_bytes(self.array(field)?))
    }

    pub(crate) fn nonzero_guid(&mut self, field: &str) -> Result<Uuid> {
        let id = self.guid(field)?;
        if id.is_nil() {
            return Err(self.fail(format_args!("{field} is the all-zero GUID")));
        }
        Ok(id)
    }

    /// `n` bytes of strict UTF-8.
    pub(crate) fn text(&mut self, n: usize, field: &str) -> Result<&'a str> {
        let bytes = self.take(n, field)?;
        std::str::from_utf8(bytes).map_err(|_| self.fail(format_args!("{field} is not strict UTF-8")))
    }

    /// Text behind a two-byte unsigned length.
    pub(crate) fn text_u16(&mut self, field: &str) -> Result<&'a str> {
        let n = self.u16(field)?;
        self.text(usize::from(n), field)
    }

    /// A result schema's short string: a signed 16-bit length, 0 to 32,767, then strict UTF-8.
    pub(crate) fn text_i16(&mut self, field: &str) -> Result<&'a str> {
        let n = self.i16(field)?;
        let n = usize::try_from(n).map_err(|_| self.fail(format_args!("{field} has the negative length {n}")))?;
        self.text(n, field)
    }

    /// A signed 32-bit length, never negative.
    pub(crate) fn length_i32(&mut self, field: &str) -> Result<usize> {
        let n = self.i32(field)?;
        usize::try_from(n).map_err(|_| self.fail(format_args!("{field} has the negative length {n}")))
    }

    /// Refuses bytes left after the last field.
    pub(crate) fn finish(&self) -> Result<()> {
        if self.pos != self.data.len() {
            return Err(self.fail(format_args!("{} bytes follow its last field", self.data.len() - self.pos)));
        }
        Ok(())
    }
}
