// SPDX-License-Identifier: Apache-2.0

//! `time`: `OffsetDateTime` is `DATETIME`, `Date` is `DATEONLY` and `Time` is `TIMEONLY`. A `PrimitiveDateTime` has
//! no offset, so it does not bind.

use mnemic_protocol::{DateOnly, DateTime, Param, TimeOnly, Value};
use time::{Date, Month, OffsetDateTime, Time, UtcOffset};

use super::{offset_minutes, whole_ticks};
use crate::bind::ToParameter;
use crate::decode::FromValue;
use crate::error::{Error, Result};

impl ToParameter for OffsetDateTime {
    fn to_parameter(&self) -> Result<Param> {
        whole_ticks(self.nanosecond(), "date and time")?;
        let offset = offset_minutes(self.offset().whole_seconds())?;
        Ok(Param::DateTime(DateTime::from_unix_nanos(self.unix_timestamp_nanos(), offset)?))
    }
}

impl ToParameter for Date {
    fn to_parameter(&self) -> Result<Param> {
        Ok(Param::DateOnly(DateOnly::from_ymd(self.year(), u32::from(u8::from(self.month())), u32::from(self.day()))?))
    }
}

impl ToParameter for Time {
    fn to_parameter(&self) -> Result<Param> {
        let ticks = whole_ticks(self.nanosecond(), "time of day")?;
        Ok(Param::TimeOnly(TimeOnly::from_hms(
            u32::from(self.hour()),
            u32::from(self.minute()),
            u32::from(self.second()),
            ticks,
        )?))
    }
}

impl FromValue for OffsetDateTime {
    fn from_value(value: &Value) -> Result<Self> {
        let value = DateTime::from_value(value)?;
        let offset = UtcOffset::from_whole_seconds(i32::from(value.offset_minutes()) * 60)
            .map_err(|_| Error::refused("the offset lies outside time's"))?;
        OffsetDateTime::from_unix_timestamp_nanos(value.unix_nanos())
            .map(|utc| utc.to_offset(offset))
            .map_err(|_| Error::refused("the instant lies outside time's"))
    }
}

impl FromValue for Date {
    fn from_value(value: &Value) -> Result<Self> {
        let (year, month, day) = DateOnly::from_value(value)?.ymd();
        let month = u8::try_from(month).ok().and_then(|m| Month::try_from(m).ok());
        let day = u8::try_from(day).ok();
        match (month, day) {
            (Some(month), Some(day)) => {
                Date::from_calendar_date(year, month, day).map_err(|_| Error::refused("the date lies outside time's"))
            }
            _ => Err(Error::refused("the date lies outside time's")),
        }
    }
}

impl FromValue for Time {
    fn from_value(value: &Value) -> Result<Self> {
        let (hour, minute, second, ticks) = TimeOnly::from_value(value)?.hms();
        let part = |n: u32| u8::try_from(n).map_err(|_| Error::refused("the time lies outside time's"));
        Time::from_hms_nano(part(hour)?, part(minute)?, part(second)?, ticks * 100)
            .map_err(|_| Error::refused("the time lies outside time's"))
    }
}
