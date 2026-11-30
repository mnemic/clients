// SPDX-License-Identifier: Apache-2.0

use std::fmt;
use std::str::FromStr;

use crate::error::ValueError;

/// A `GUID`: the 16 bytes of an RFC 9562 UUID in network byte order, as every place on the wire carries it
/// (`values.md#guid`). Its order is its bytes' order, which orders `SEQUENTIAL` keys as the values do.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Uuid([u8; 16]);

impl Uuid {
    /// The UUID whose 16 bytes, in RFC 9562 order, are this number's, most significant byte first.
    #[must_use]
    pub const fn from_u128(value: u128) -> Self {
        Self(value.to_be_bytes())
    }

    /// The UUID's bytes as a number, most significant byte first.
    #[must_use]
    pub const fn as_u128(&self) -> u128 {
        u128::from_be_bytes(self.0)
    }

    /// The all-zero GUID, a valid value.
    pub const NIL: Self = Self([0; 16]);

    /// The GUID of these 16 bytes, most significant first.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// The 16 bytes, most significant first.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// The 16 bytes, most significant first.
    #[must_use]
    pub const fn into_bytes(self) -> [u8; 16] {
        self.0
    }

    /// Whether this is the all-zero GUID.
    #[must_use]
    pub fn is_nil(&self) -> bool {
        self.0 == [0; 16]
    }
}

impl fmt::Display for Uuid {
    /// The canonical text: 36 lowercase characters in groups of 8, 4, 4, 4 and 12 hexadecimal digits.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        let mut text = [0u8; 36];
        let mut at = 0;
        for (i, byte) in self.0.iter().enumerate() {
            if matches!(i, 4 | 6 | 8 | 10) {
                text[at] = b'-';
                at += 1;
            }
            text[at] = DIGITS[usize::from(byte >> 4)];
            text[at + 1] = DIGITS[usize::from(byte & 15)];
            at += 2;
        }
        // The text is ASCII by construction.
        f.write_str(std::str::from_utf8(&text).map_err(|_| fmt::Error)?)
    }
}

impl fmt::Debug for Uuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Uuid({self})")
    }
}

fn hex_digit(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

impl FromStr for Uuid {
    type Err = ValueError;

    /// Reads the hyphenated form, 8, 4, 4, 4 and 12 hexadecimal digits in either case.
    fn from_str(text: &str) -> Result<Self, ValueError> {
        let refuse = || ValueError::new(format!("{text:?} is no GUID such as 0192f0c4-7a3e-7b21-9c4d-5e6f708192a3"));
        let bytes = text.as_bytes();
        if bytes.len() != 36 {
            return Err(refuse());
        }
        let mut out = [0u8; 16];
        let mut at = 0;
        for (i, slot) in out.iter_mut().enumerate() {
            if matches!(i, 4 | 6 | 8 | 10) {
                if bytes[at] != b'-' {
                    return Err(refuse());
                }
                at += 1;
            }
            let high = hex_digit(bytes[at]).ok_or_else(refuse)?;
            let low = hex_digit(bytes[at + 1]).ok_or_else(refuse)?;
            *slot = high << 4 | low;
            at += 2;
        }
        Ok(Self(out))
    }
}

impl From<[u8; 16]> for Uuid {
    fn from(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }
}

impl From<Uuid> for [u8; 16] {
    fn from(id: Uuid) -> Self {
        id.0
    }
}
