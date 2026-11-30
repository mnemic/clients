// SPDX-License-Identifier: Apache-2.0

//! `jiff`: `ZonedDateTime` and `Timestamp` bind as `DATETIME`, and a `DATETIME` reads as a `ZonedDateTime` in the
//! fixed zone of its offset, or as a `Timestamp` when its offset is zero; `civil::Date` is `DATEONLY` and
//! `civil::Time` `TIMEONLY`. A `civil::DateTime` has no offset, so it does not bind.

use jiff::civil;
use jiff::tz::{Offset, TimeZone};
use jiff::{Timestamp, ZonedDateTime};
use mnemic_protocol::{DateOnly, DateTime, Param, TimeOnly, Value};

use super::{offset_minutes, whole_ticks};
use crate::bind::ToParameter;
use crate::decode::FromValue;
use crate::error::{Error, Result};

fn datetime(timestamp: Timestamp, offset_seconds: i32) -> Result<Param> {
    let subsec = u32::try_from(timestamp.subsec_nanosecond().rem_euclid(1_000_000_000)).unwrap_or(0);
    whole_ticks(subsec, "date and time")?;
    let offset = offset_minutes(offset_seconds)?;
    Ok(Param::DateTime(DateTime::from_unix_nanos(timestamp.as_nanosecond(), offset)?))
}

impl ToParameter for Timestamp {
    fn to_parameter(&self) -> Result<Param> {
        datetime(*self, 0)
    }
}

impl ToParameter for ZonedDateTime {
    fn to_parameter(&self) -> Result<Param> {
        datetime(self.timestamp(), self.offset().seconds())
    }
}

impl ToParameter for civil::Date {
    fn to_parameter(&self) -> Result<Param> {
        let month = u32::try_from(self.month()).unwrap_or(0);
        let day = u32::try_from(self.day()).unwrap_or(0);
        Ok(Param::DateOnly(DateOnly::from_ymd(i32::from(self.year()), month, day)?))
    }
}

impl ToParameter for civil::Time {
    fn to_parameter(&self) -> Result<Param> {
        let part = |n: i8| u32::try_from(n).unwrap_or(0);
        let ticks = whole_ticks(u32::try_from(self.subsec_nanosecond()).unwrap_or(0), "time of day")?;
        Ok(Param::TimeOnly(TimeOnly::from_hms(part(self.hour()), part(self.minute()), part(self.second()), ticks)?))
    }
}

fn timestamp(value: DateTime) -> Result<Timestamp> {
    Timestamp::from_nanosecond(value.unix_nanos()).map_err(|_| Error::refused("the instant lies outside jiff's"))
}

impl FromValue for ZonedDateTime {
    fn from_value(value: &Value) -> Result<Self> {
        let value = DateTime::from_value(value)?;
        let offset = Offset::from_seconds(i32::from(value.offset_minutes()) * 60)
            .map_err(|_| Error::refused("the offset lies outside jiff's"))?;
        Ok(timestamp(value)?.to_zoned_datetime(TimeZone::fixed(offset)))
    }
}

impl FromValue for Timestamp {
    fn from_value(value: &Value) -> Result<Self> {
        let value = DateTime::from_value(value)?;
        if value.offset_minutes() != 0 {
            return Err(Error::refused(format!(
                "{value} has an offset a Timestamp would drop; read it as a ZonedDateTime"
            )));
        }
        timestamp(value)
    }
}

impl FromValue for civil::Date {
    fn from_value(value: &Value) -> Result<Self> {
        let (year, month, day) = DateOnly::from_value(value)?.ymd();
        let refuse = || Error::refused("the date lies outside jiff's");
        civil::Date::new(
            i16::try_from(year).map_err(|_| refuse())?,
            i8::try_from(month).map_err(|_| refuse())?,
            i8::try_from(day).map_err(|_| refuse())?,
        )
        .map_err(|_| refuse())
    }
}

impl FromValue for civil::Time {
    fn from_value(value: &Value) -> Result<Self> {
        let (hour, minute, second, ticks) = TimeOnly::from_value(value)?.hms();
        let refuse = || Error::refused("the time lies outside jiff's");
        let part = |n: u32| i8::try_from(n).map_err(|_| refuse());
        let nanos = i32::try_from(ticks * 100).map_err(|_| refuse())?;
        civil::Time::new(part(hour)?, part(minute)?, part(second)?, nanos).map_err(|_| refuse())
    }
}
