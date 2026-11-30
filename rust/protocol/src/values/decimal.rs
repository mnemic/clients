// SPDX-License-Identifier: Apache-2.0

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

use crate::error::ValueError;

/// An exact `DECIMAL`: a 96-bit unsigned mantissa, a scale of 0 to 28 and a sign, exactly as the wire holds it
/// (`values.md#decimal`). The scale is part of the value's bytes, so `1.0` and `1.00` are different values that
/// MQL compares equal, and a negative zero (`-0.00`) keeps its sign.
///
/// `==` and `Hash` compare what the bytes hold: the mantissa, the scale and the sign, so `1.0 != 1.00` and
/// `-0.00 != 0.00`, which is what a value read back and sent again must keep. `Ord` orders by value, as MQL does,
/// and orders values MQL compares equal by their scale and then a negative zero before a positive one, so it agrees
/// with `==`. [`Decimal::cmp_value`] and [`Decimal::eq_value`] compare by value alone.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Decimal {
    mantissa: u128,
    scale: u8,
    negative: bool,
}

const POWERS: [u128; 29] = {
    let mut powers = [1u128; 29];
    let mut i = 1;
    while i < 29 {
        powers[i] = powers[i - 1] * 10;
        i += 1;
    }
    powers
};

impl Decimal {
    /// The largest scale, 28.
    pub const MAX_SCALE: u8 = 28;
    /// The largest mantissa, 2^96 − 1.
    pub const MAX_MANTISSA: u128 = (1 << 96) - 1;
    /// Zero, scale 0.
    pub const ZERO: Self = Self { mantissa: 0, scale: 0, negative: false };

    /// The value `(−1)^negative × mantissa ÷ 10^scale`, refusing a mantissa of 2^96 or more or a scale above 28.
    pub fn new(mantissa: u128, scale: u8, negative: bool) -> Result<Self, ValueError> {
        if mantissa > Self::MAX_MANTISSA {
            return Err(ValueError::new(format!("a DECIMAL's mantissa is below 2^96, not {mantissa}")));
        }
        if scale > Self::MAX_SCALE {
            return Err(ValueError::new(format!("a DECIMAL's scale lies from 0 to 28, not {scale}")));
        }
        Ok(Self { mantissa, scale, negative })
    }

    /// The decimal the 16 wire bytes hold (`lo`, `mid`, `hi`, `flags`, each little-endian), refusing a set reserved bit
    /// of the flags word or a scale above 28.
    pub fn from_bytes(bytes: &[u8; 16]) -> Result<Self, ValueError> {
        let word = |i: usize| u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
        let flags = word(12);
        if flags & 0x7F00_FFFF != 0 {
            return Err(ValueError::new(format!("a DECIMAL's flags word 0x{flags:08x} sets a reserved bit")));
        }
        // Bits 16 to 23 of the little-endian flags word are its third byte.
        let scale = bytes[14];
        let mantissa = u128::from(word(0)) | u128::from(word(4)) << 32 | u128::from(word(8)) << 64;
        Self::new(mantissa, scale, flags & 0x8000_0000 != 0)
    }

    /// The 16 wire bytes.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[..12].copy_from_slice(&self.mantissa.to_le_bytes()[..12]);
        let flags = u32::from(self.scale) << 16 | if self.negative { 0x8000_0000 } else { 0 };
        out[12..].copy_from_slice(&flags.to_le_bytes());
        out
    }

    /// The unsigned mantissa.
    #[must_use]
    pub const fn mantissa(&self) -> u128 {
        self.mantissa
    }

    /// The scale, 0 to 28: the number of digits after the point.
    #[must_use]
    pub const fn scale(&self) -> u8 {
        self.scale
    }

    /// Whether the sign bit is set, a negative zero included.
    #[must_use]
    pub const fn is_sign_negative(&self) -> bool {
        self.negative
    }

    /// Whether the value is zero, of either sign and any scale.
    #[must_use]
    pub const fn is_zero(&self) -> bool {
        self.mantissa == 0
    }

    /// The unscaled integer with its sign: `-12.345` is −12345.
    #[must_use]
    pub fn unscaled(&self) -> i128 {
        // The mantissa is below 2^96, so it and its negation fit an i128.
        let magnitude = i128::try_from(self.mantissa).unwrap_or(i128::MAX);
        if self.negative { -magnitude } else { magnitude }
    }

    /// The same value with the sign flipped; a zero becomes a zero of the other sign.
    #[must_use]
    pub const fn negate(self) -> Self {
        Self { negative: !self.negative, ..self }
    }

    /// Compares by value, as MQL does: `1.0` equals `1.00` and `-0.00` equals `0`.
    #[must_use]
    pub fn cmp_value(&self, other: &Self) -> Ordering {
        let sign = |d: &Self| {
            if d.mantissa == 0 {
                0
            } else if d.negative {
                -1
            } else {
                1
            }
        };
        let (a, b) = (sign(self), sign(other));
        if a != b || a == 0 {
            return a.cmp(&b);
        }
        let magnitude = cmp_magnitude(self, other);
        if a < 0 { magnitude.reverse() } else { magnitude }
    }

    /// Whether the two hold the same value, whatever their scales and the signs of their zeros.
    #[must_use]
    pub fn eq_value(&self, other: &Self) -> bool {
        self.cmp_value(other) == Ordering::Equal
    }

    /// The same value at `scale`, refusing a scale that would drop a nonzero digit or a mantissa that would not fit.
    pub fn rescale(&self, scale: u8) -> Result<Self, ValueError> {
        if scale > Self::MAX_SCALE {
            return Err(ValueError::new(format!("a DECIMAL's scale lies from 0 to 28, not {scale}")));
        }
        let mantissa = if scale >= self.scale {
            self.mantissa.checked_mul(POWERS[usize::from(scale - self.scale)]).filter(|m| *m <= Self::MAX_MANTISSA)
        } else {
            let divisor = POWERS[usize::from(self.scale - scale)];
            self.mantissa.is_multiple_of(divisor).then(|| self.mantissa / divisor)
        };
        match mantissa {
            Some(mantissa) => Ok(Self { mantissa, scale, negative: self.negative }),
            None => Err(ValueError::new(format!("{self} cannot be written at scale {scale} without changing it"))),
        }
    }

    /// The value as an integer, when it is one: `12.00` is 12, `12.5` is `None`.
    #[must_use]
    pub fn to_i128(&self) -> Option<i128> {
        let divisor = POWERS[usize::from(self.scale)];
        if !self.mantissa.is_multiple_of(divisor) {
            return None;
        }
        let magnitude = i128::try_from(self.mantissa / divisor).ok()?;
        Some(if self.negative { -magnitude } else { magnitude })
    }
}

fn cmp_magnitude(a: &Decimal, b: &Decimal) -> Ordering {
    match a.scale.cmp(&b.scale) {
        Ordering::Equal => a.mantissa.cmp(&b.mantissa),
        // An aligned mantissa that overflows is larger than any mantissa below 2^96.
        Ordering::Less => match a.mantissa.checked_mul(POWERS[usize::from(b.scale - a.scale)]) {
            Some(aligned) => aligned.cmp(&b.mantissa),
            None => Ordering::Greater,
        },
        Ordering::Greater => match b.mantissa.checked_mul(POWERS[usize::from(a.scale - b.scale)]) {
            Some(aligned) => a.mantissa.cmp(&aligned),
            None => Ordering::Less,
        },
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        self.cmp_value(other).then(self.scale.cmp(&other.scale)).then(other.negative.cmp(&self.negative))
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Decimal {
    /// The exact text, the scale kept: `1.00`, `-12.345`, `-0.00`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = self.mantissa.to_string();
        let scale = usize::from(self.scale);
        let mut text = String::with_capacity(digits.len() + scale + 3);
        if self.negative {
            text.push('-');
        }
        if digits.len() <= scale {
            text.push_str("0.");
            text.extend(std::iter::repeat_n('0', scale - digits.len()));
            text.push_str(&digits);
        } else {
            let (whole, fraction) = digits.split_at(digits.len() - scale);
            text.push_str(whole);
            if scale > 0 {
                text.push('.');
                text.push_str(fraction);
            }
        }
        f.pad(&text)
    }
}

impl fmt::Debug for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Decimal({self})")
    }
}

impl FromStr for Decimal {
    type Err = ValueError;

    /// Reads `[+|-]digits[.digits]`, keeping the scale the text has and the sign of a zero; a value of more than 28
    /// fraction digits or a mantissa of 2^96 or more is refused, never rounded.
    fn from_str(text: &str) -> Result<Self, ValueError> {
        let refuse = || ValueError::new(format!("{text:?} is no DECIMAL such as -12.50"));
        let (negative, rest) = match text.as_bytes().first() {
            Some(b'-') => (true, &text[1..]),
            Some(b'+') => (false, &text[1..]),
            _ => (false, text),
        };
        let (whole, fraction) = rest.split_once('.').unwrap_or((rest, ""));
        if whole.is_empty() || (rest.contains('.') && fraction.is_empty()) {
            return Err(refuse());
        }
        if fraction.len() > usize::from(Self::MAX_SCALE) {
            return Err(ValueError::new(format!("{text:?} has more than 28 digits after its point")));
        }
        let mut mantissa: u128 = 0;
        for c in whole.bytes().chain(fraction.bytes()) {
            if !c.is_ascii_digit() {
                return Err(refuse());
            }
            mantissa = mantissa
                .checked_mul(10)
                .and_then(|m| m.checked_add(u128::from(c - b'0')))
                .filter(|m| *m <= Self::MAX_MANTISSA)
                .ok_or_else(|| ValueError::new(format!("{text:?} needs a mantissa of 2^96 or more")))?;
        }
        // The fraction holds at most 28 digits, so its length fits a u8.
        Self::new(mantissa, u8::try_from(fraction.len()).map_err(|_| refuse())?, negative)
    }
}

macro_rules! from_integer {
    ($($t:ty),*) => {$(
        impl From<$t> for Decimal {
            fn from(value: $t) -> Self {
                Self { mantissa: u128::from(value.unsigned_abs()), scale: 0, negative: value < 0 }
            }
        }
    )*};
}

from_integer!(i8, i16, i32, i64);

macro_rules! from_unsigned {
    ($($t:ty),*) => {$(
        impl From<$t> for Decimal {
            fn from(value: $t) -> Self {
                Self { mantissa: u128::from(value), scale: 0, negative: false }
            }
        }
    )*};
}

from_unsigned!(u8, u16, u32, u64);

impl TryFrom<i128> for Decimal {
    type Error = ValueError;

    /// The integer at scale 0, refusing one of 2^96 or more in magnitude.
    fn try_from(value: i128) -> Result<Self, ValueError> {
        Self::new(value.unsigned_abs(), 0, value < 0)
    }
}

impl TryFrom<u128> for Decimal {
    type Error = ValueError;

    /// The integer at scale 0, refusing one of 2^96 or more.
    fn try_from(value: u128) -> Result<Self, ValueError> {
        Self::new(value, 0, false)
    }
}
