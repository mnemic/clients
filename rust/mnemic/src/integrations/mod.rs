// SPDX-License-Identifier: Apache-2.0

//! Bindings and readings of other crates' types, each behind its feature, each refusing a value it would change.

#[cfg(feature = "bytes")]
mod bytes;
#[cfg(feature = "jiff")]
mod jiff;
#[cfg(feature = "rust_decimal")]
mod rust_decimal;
#[cfg(feature = "time")]
mod time;
#[cfg(feature = "uuid")]
mod uuid;

/// The ticks of 100 ns a count of nanoseconds holds, refusing one that is no whole number of ticks.
#[cfg(any(feature = "jiff", feature = "time"))]
pub(crate) fn whole_ticks(nanos: u32, what: &str) -> crate::Result<u32> {
    if nanos.is_multiple_of(100) {
        Ok(nanos / 100)
    } else {
        Err(crate::Error::refused(format!(
            "the {what} has {nanos} ns past its second, which is no whole number of 100 ns ticks; round it first"
        )))
    }
}

/// An offset from UTC in seconds as whole minutes within ±14:00, refusing any other.
#[cfg(any(feature = "jiff", feature = "time"))]
pub(crate) fn offset_minutes(seconds: i32) -> crate::Result<i16> {
    if seconds % 60 != 0 {
        return Err(crate::Error::refused(format!("the offset of {seconds} s is no whole number of minutes")));
    }
    i16::try_from(seconds / 60)
        .ok()
        .filter(|m| m.unsigned_abs() <= mnemic_protocol::MAX_OFFSET_MINUTES.unsigned_abs())
        .ok_or_else(|| crate::Error::refused(format!("the offset of {seconds} s lies outside ±14:00")))
}
