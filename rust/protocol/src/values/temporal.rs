// SPDX-License-Identifier: Apache-2.0

//! `DATETIME`, `DATEONLY` and `TIMEONLY`: ticks of 100 nanoseconds in the proleptic Gregorian calendar, tick 0 the
//! midnight that starts 0001-01-01 (`values.md#date-and-time`).

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

use crate::error::ValueError;

/// Ticks of 100 ns in one second.
pub const TICKS_PER_SECOND: i64 = 10_000_000;
/// Ticks in one minute.
pub const TICKS_PER_MINUTE: i64 = 60 * TICKS_PER_SECOND;
/// Ticks in one day.
pub const TICKS_PER_DAY: i64 = 86_400 * TICKS_PER_SECOND;
/// The last tick, 9999-12-31T23:59:59.9999999.
pub const MAX_TICKS: i64 = 3_155_378_975_999_999_999;
/// The last day number, 9999-12-31.
pub const MAX_DAY_NUMBER: i32 = 3_652_058;
/// The tick of the Unix epoch, 1970-01-01T00:00:00Z.
pub const UNIX_EPOCH_TICKS: i64 = 621_355_968_000_000_000;
/// The day number of 1970-01-01.
pub const UNIX_EPOCH_DAY: i32 = 719_162;
/// The largest offset from UTC, in minutes: ±14:00.
pub const MAX_OFFSET_MINUTES: i16 = 840;

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant, *chrono-Compatible Low-Level Date
/// Algorithms*, `days_from_civil`).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let mp = i64::from((month + 9) % 12);
    let day_of_year = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + day_of_year;
    era * 146_097 + doe - 719_468
}

/// The proleptic Gregorian date of a count of days since 1970-01-01 (Hinnant, `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let day_of_year = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * day_of_year + 2) / 153;
    // Both lie in small ranges: the day from 1 to 31, the month from 1 to 12.
    let day = u32::try_from(day_of_year - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        _ => 28,
    }
}

/// A `DATEONLY`: a calendar date from 0001-01-01 to 9999-12-31, held as its day number, the days since 0001-01-01.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct DateOnly(i32);

impl DateOnly {
    /// 0001-01-01.
    pub const MIN: Self = Self(0);
    /// 9999-12-31.
    pub const MAX: Self = Self(MAX_DAY_NUMBER);

    /// The date of a day number, 0 to 3,652,058.
    pub fn from_day_number(day: i32) -> Result<Self, ValueError> {
        if !(0..=MAX_DAY_NUMBER).contains(&day) {
            return Err(ValueError::new(format!("a DATEONLY's day number lies from 0 to {MAX_DAY_NUMBER}, not {day}")));
        }
        Ok(Self(day))
    }

    /// The date of a year from 1 to 9999, a month from 1 to 12 and a day of that month.
    pub fn from_ymd(year: i32, month: u32, day: u32) -> Result<Self, ValueError> {
        let year64 = i64::from(year);
        if !(1..=9999).contains(&year) || !(1..=12).contains(&month) || day < 1 || day > days_in_month(year64, month) {
            return Err(ValueError::new(format!(
                "{year:04}-{month:02}-{day:02} is no date from 0001-01-01 to 9999-12-31"
            )));
        }
        let number = days_from_civil(year64, month, day) + i64::from(UNIX_EPOCH_DAY);
        Self::from_day_number(i32::try_from(number).map_err(|_| ValueError::new("the date lies outside the range"))?)
    }

    /// The day number: days since 0001-01-01.
    #[must_use]
    pub const fn day_number(self) -> i32 {
        self.0
    }

    /// The year, month and day.
    #[must_use]
    pub fn ymd(self) -> (i32, u32, u32) {
        let (year, month, day) = civil_from_days(i64::from(self.0) - i64::from(UNIX_EPOCH_DAY));
        // The year of a day number in range lies from 1 to 9999.
        (i32::try_from(year).unwrap_or(1), month, day)
    }
}

impl fmt::Display for DateOnly {
    /// `yyyy-MM-dd`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (year, month, day) = self.ymd();
        write!(f, "{year:04}-{month:02}-{day:02}")
    }
}

impl fmt::Debug for DateOnly {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DateOnly({self})")
    }
}

fn digits(text: &[u8]) -> Option<u32> {
    if text.is_empty() || !text.iter().all(u8::is_ascii_digit) {
        return None;
    }
    text.iter().try_fold(0u32, |n, c| n.checked_mul(10)?.checked_add(u32::from(c - b'0')))
}

fn parse_date(text: &[u8]) -> Option<(i32, u32, u32)> {
    if text.len() != 10 || text[4] != b'-' || text[7] != b'-' {
        return None;
    }
    Some((i32::try_from(digits(&text[..4])?).ok()?, digits(&text[5..7])?, digits(&text[8..10])?))
}

impl FromStr for DateOnly {
    type Err = ValueError;

    /// Reads `yyyy-MM-dd`.
    fn from_str(text: &str) -> Result<Self, ValueError> {
        let (year, month, day) = parse_date(text.as_bytes())
            .ok_or_else(|| ValueError::new(format!("{text:?} is no DATEONLY such as 2024-02-29")))?;
        Self::from_ymd(year, month, day)
    }
}

/// A `TIMEONLY`: a time of day as ticks of 100 ns since midnight, from 00:00 to 23:59:59.9999999.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct TimeOnly(i64);

impl TimeOnly {
    /// Midnight.
    pub const MIDNIGHT: Self = Self(0);
    /// 23:59:59.9999999.
    pub const MAX: Self = Self(TICKS_PER_DAY - 1);

    /// The time `ticks` after midnight, 0 to 863,999,999,999.
    pub fn from_ticks(ticks: i64) -> Result<Self, ValueError> {
        if !(0..TICKS_PER_DAY).contains(&ticks) {
            return Err(ValueError::new(format!("a TIMEONLY lies from 0 to {} ticks, not {ticks}", TICKS_PER_DAY - 1)));
        }
        Ok(Self(ticks))
    }

    /// The time of an hour, a minute, a second and the ticks of 100 ns past that second (0 to 9,999,999).
    pub fn from_hms(hour: u32, minute: u32, second: u32, ticks: u32) -> Result<Self, ValueError> {
        if hour > 23 || minute > 59 || second > 59 || i64::from(ticks) >= TICKS_PER_SECOND {
            return Err(ValueError::new(format!(
                "{hour:02}:{minute:02}:{second:02} and {ticks} ticks is no time of day"
            )));
        }
        Ok(Self(
            (i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second)) * TICKS_PER_SECOND + i64::from(ticks),
        ))
    }

    /// The ticks since midnight.
    #[must_use]
    pub const fn ticks(self) -> i64 {
        self.0
    }

    /// The hour, minute, second and the ticks past that second.
    #[must_use]
    pub fn hms(self) -> (u32, u32, u32, u32) {
        let seconds = self.0 / TICKS_PER_SECOND;
        // Each part lies in a small range by construction.
        let part = |n: i64| u32::try_from(n).unwrap_or(0);
        (part(seconds / 3600), part(seconds / 60 % 60), part(seconds % 60), part(self.0 % TICKS_PER_SECOND))
    }
}

impl fmt::Display for TimeOnly {
    /// `HH:mm:ss.fffffff`, seven fraction digits.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (hour, minute, second, ticks) = self.hms();
        write!(f, "{hour:02}:{minute:02}:{second:02}.{ticks:07}")
    }
}

impl fmt::Debug for TimeOnly {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TimeOnly({self})")
    }
}

/// Reads `HH:mm:ss` and an optional fraction of 1 to 7 digits.
fn parse_time(text: &[u8]) -> Option<(u32, u32, u32, u32)> {
    if text.len() < 8 || text[2] != b':' || text[5] != b':' {
        return None;
    }
    let (hour, minute, second) = (digits(&text[..2])?, digits(&text[3..5])?, digits(&text[6..8])?);
    let ticks = match &text[8..] {
        [] => 0,
        [b'.', fraction @ ..] if (1..=7).contains(&fraction.len()) => {
            digits(fraction)? * 10u32.pow(7 - u32::try_from(fraction.len()).ok()?)
        }
        _ => return None,
    };
    Some((hour, minute, second, ticks))
}

impl FromStr for TimeOnly {
    type Err = ValueError;

    /// Reads `HH:mm:ss`, with a fraction of up to seven digits.
    fn from_str(text: &str) -> Result<Self, ValueError> {
        let (hour, minute, second, ticks) = parse_time(text.as_bytes())
            .ok_or_else(|| ValueError::new(format!("{text:?} is no TIMEONLY such as 12:34:56.7890123")))?;
        Self::from_hms(hour, minute, second, ticks)
    }
}

/// A `DATETIME`: an instant, as UTC ticks of 100 ns since 0001-01-01T00:00:00Z, and the offset from UTC of the wall
/// clock it was written in, in whole minutes from −14:00 to +14:00. Both the instant and the local time lie from
/// 0001-01-01 to 9999-12-31T23:59:59.9999999.
///
/// `==` and `Hash` compare the instant and the offset, as the conformance kit compares two values; `Ord` orders by
/// the instant, as MQL does, and instants that are equal by their offsets. [`DateTime::cmp_instant`] compares the
/// instants alone.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct DateTime {
    utc_ticks: i64,
    offset_minutes: i16,
}

impl DateTime {
    /// 0001-01-01T00:00:00Z.
    pub const MIN: Self = Self { utc_ticks: 0, offset_minutes: 0 };
    /// 9999-12-31T23:59:59.9999999Z.
    pub const MAX: Self = Self { utc_ticks: MAX_TICKS, offset_minutes: 0 };
    /// The Unix epoch, 1970-01-01T00:00:00Z.
    pub const UNIX_EPOCH: Self = Self { utc_ticks: UNIX_EPOCH_TICKS, offset_minutes: 0 };

    /// The instant `utc_ticks` with the wall clock `offset_minutes` from UTC, refusing an instant, an offset or a
    /// local time outside its range.
    pub fn new(utc_ticks: i64, offset_minutes: i16) -> Result<Self, ValueError> {
        if !(0..=MAX_TICKS).contains(&utc_ticks) {
            return Err(ValueError::new(format!(
                "a DATETIME's instant lies from 0 to {MAX_TICKS} ticks, not {utc_ticks}"
            )));
        }
        if !(-MAX_OFFSET_MINUTES..=MAX_OFFSET_MINUTES).contains(&offset_minutes) {
            return Err(ValueError::new(format!(
                "a DATETIME's offset lies from -840 to 840 minutes, not {offset_minutes}"
            )));
        }
        let local = utc_ticks + i64::from(offset_minutes) * TICKS_PER_MINUTE;
        if !(0..=MAX_TICKS).contains(&local) {
            return Err(ValueError::new("the DATETIME's wall clock lies outside 0001-01-01 to 9999-12-31"));
        }
        Ok(Self { utc_ticks, offset_minutes })
    }

    /// The instant `utc_ticks` at offset 0.
    pub fn from_utc_ticks(utc_ticks: i64) -> Result<Self, ValueError> {
        Self::new(utc_ticks, 0)
    }

    /// The wall clock `date` and `time` at `offset_minutes` from UTC.
    pub fn from_local(date: DateOnly, time: TimeOnly, offset_minutes: i16) -> Result<Self, ValueError> {
        let local = i64::from(date.day_number()) * TICKS_PER_DAY + time.ticks();
        Self::new(local - i64::from(offset_minutes) * TICKS_PER_MINUTE, offset_minutes)
    }

    /// The instant `nanos` nanoseconds after the Unix epoch at `offset_minutes`, refusing a count that is no whole
    /// number of 100 ns ticks.
    pub fn from_unix_nanos(nanos: i128, offset_minutes: i16) -> Result<Self, ValueError> {
        if nanos % 100 != 0 {
            return Err(ValueError::new(format!(
                "{nanos} ns is no whole number of 100 ns ticks; round it before binding it as a DATETIME"
            )));
        }
        let ticks = i64::try_from(nanos / 100 + i128::from(UNIX_EPOCH_TICKS))
            .map_err(|_| ValueError::new("the instant lies outside the DATETIME range"))?;
        Self::new(ticks, offset_minutes)
    }

    /// The UTC ticks since 0001-01-01T00:00:00Z.
    #[must_use]
    pub const fn utc_ticks(self) -> i64 {
        self.utc_ticks
    }

    /// The offset from UTC, in minutes.
    #[must_use]
    pub const fn offset_minutes(self) -> i16 {
        self.offset_minutes
    }

    /// The wall clock's ticks since 0001-01-01T00:00:00.
    #[must_use]
    pub fn local_ticks(self) -> i64 {
        self.utc_ticks + i64::from(self.offset_minutes) * TICKS_PER_MINUTE
    }

    /// Nanoseconds since the Unix epoch, exactly.
    #[must_use]
    pub fn unix_nanos(self) -> i128 {
        (i128::from(self.utc_ticks) - i128::from(UNIX_EPOCH_TICKS)) * 100
    }

    /// The same instant at another offset, refusing one whose wall clock would leave the range.
    pub fn with_offset(self, offset_minutes: i16) -> Result<Self, ValueError> {
        Self::new(self.utc_ticks, offset_minutes)
    }

    /// The wall clock's date.
    #[must_use]
    pub fn date(self) -> DateOnly {
        // The local time lies in range, so its day number does too.
        DateOnly(i32::try_from(self.local_ticks() / TICKS_PER_DAY).unwrap_or(0))
    }

    /// The wall clock's time of day.
    #[must_use]
    pub fn time(self) -> TimeOnly {
        TimeOnly(self.local_ticks() % TICKS_PER_DAY)
    }

    /// Compares the instants alone, as MQL compares two `DATETIME` values.
    #[must_use]
    pub fn cmp_instant(&self, other: &Self) -> Ordering {
        self.utc_ticks.cmp(&other.utc_ticks)
    }

    /// Whether the two are the same instant, whatever their offsets.
    #[must_use]
    pub fn same_instant(&self, other: &Self) -> bool {
        self.utc_ticks == other.utc_ticks
    }
}

impl fmt::Display for DateTime {
    /// ISO 8601 with seven fraction digits and the offset: `2024-06-15T10:30:45.1234567+02:00`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let offset = self.offset_minutes;
        let sign = if offset < 0 { '-' } else { '+' };
        let magnitude = offset.unsigned_abs();
        write!(f, "{}T{}{sign}{:02}:{:02}", self.date(), self.time(), magnitude / 60, magnitude % 60)
    }
}

impl fmt::Debug for DateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DateTime({self})")
    }
}

impl FromStr for DateTime {
    type Err = ValueError;

    /// Reads ISO 8601: `yyyy-MM-ddTHH:mm:ss`, a fraction of up to seven digits, and `Z` or an offset `±HH:mm`.
    fn from_str(text: &str) -> Result<Self, ValueError> {
        let refuse = || ValueError::new(format!("{text:?} is no DATETIME such as 2024-06-15T10:30:45.1234567+02:00"));
        let bytes = text.as_bytes();
        if bytes.len() < 20 || bytes[10] != b'T' {
            return Err(refuse());
        }
        let (year, month, day) = parse_date(&bytes[..10]).ok_or_else(refuse)?;
        let rest = &bytes[11..];
        let (clock, offset) = if rest.last() == Some(&b'Z') {
            (&rest[..rest.len() - 1], 0i16)
        } else if rest.len() >= 6 {
            let (clock, zone) = rest.split_at(rest.len() - 6);
            let sign = match zone[0] {
                b'+' => 1,
                b'-' => -1,
                _ => return Err(refuse()),
            };
            if zone[3] != b':' {
                return Err(refuse());
            }
            let (hours, minutes) = (digits(&zone[1..3]).ok_or_else(refuse)?, digits(&zone[4..6]).ok_or_else(refuse)?);
            if minutes > 59 {
                return Err(refuse());
            }
            let total = i16::try_from(hours * 60 + minutes).map_err(|_| refuse())?;
            (clock, sign * total)
        } else {
            return Err(refuse());
        };
        let (hour, minute, second, ticks) = parse_time(clock).ok_or_else(refuse)?;
        Self::from_local(
            DateOnly::from_ymd(year, month, day)?,
            TimeOnly::from_hms(hour, minute, second, ticks)?,
            offset,
        )
    }
}
