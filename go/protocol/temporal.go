// SPDX-License-Identifier: Apache-2.0

package protocol

import (
	"errors"
	"fmt"
	"sync/atomic"
	"time"
)

// Time values count ticks of 100 nanoseconds in the proleptic Gregorian calendar; tick 0 is midnight at the start of
// 0001-01-01 (values.md#date-and-time).
const (
	// TicksPerSecond is the number of ticks in a second.
	TicksPerSecond = 10_000_000
	// TicksPerDay is the number of ticks in a day.
	TicksPerDay = 86_400 * TicksPerSecond
	// MaxTicks is 9999-12-31T23:59:59.9999999, the last instant a DATETIME holds.
	MaxTicks = 3_155_378_975_999_999_999
	// MaxOffsetMinutes bounds a DATETIME's offset from UTC, ±14:00.
	MaxOffsetMinutes = 840
	// MaxDayNumber is 9999-12-31 as days since 0001-01-01.
	MaxDayNumber = 3_652_058

	// unixEpochSeconds is the Unix epoch as seconds since 0001-01-01.
	unixEpochSeconds = 62_135_596_800
)

// zones holds one fixed zone per offset, made when first needed, so a decoded DATETIME's location is shared.
var zones [2*MaxOffsetMinutes + 1]atomic.Pointer[time.Location]

func fixedZone(offsetMinutes int) *time.Location {
	if offsetMinutes == 0 {
		return time.UTC
	}
	slot := &zones[offsetMinutes+MaxOffsetMinutes]
	if zone := slot.Load(); zone != nil {
		return zone
	}
	zone := time.FixedZone("", offsetMinutes*60)
	if slot.CompareAndSwap(nil, zone) {
		return zone
	}
	return slot.Load()
}

// TimeFromTicks is the DATETIME of utcTicks and offsetMinutes as a time.Time in a fixed zone of that offset (time.UTC
// for offset 0), refusing an instant, an offset or a wall clock outside the type's range. Every DATETIME has exactly
// one such time.Time, and DateTimeTicks gives back the same two numbers.
func TimeFromTicks(utcTicks int64, offsetMinutes int16) (time.Time, error) {
	if msg := checkDateTime(utcTicks, int(offsetMinutes)); msg != "" {
		return time.Time{}, errors.New("mnemic: " + msg)
	}
	return timeOf(utcTicks, int(offsetMinutes)), nil
}

func timeOf(utcTicks int64, offsetMinutes int) time.Time {
	seconds := utcTicks/TicksPerSecond - unixEpochSeconds
	nanos := (utcTicks % TicksPerSecond) * 100
	return time.Unix(seconds, nanos).In(fixedZone(offsetMinutes))
}

func checkDateTime(utcTicks int64, offsetMinutes int) string {
	if utcTicks < 0 || utcTicks > MaxTicks {
		return fmt.Sprintf("a DATETIME's instant of %d ticks lies outside 0 to %d", utcTicks, int64(MaxTicks))
	}
	if offsetMinutes < -MaxOffsetMinutes || offsetMinutes > MaxOffsetMinutes {
		return fmt.Sprintf("a DATETIME's offset of %d minutes lies outside -840 to 840", offsetMinutes)
	}
	local := utcTicks + int64(offsetMinutes)*60*TicksPerSecond
	if local < 0 || local > MaxTicks {
		return "a DATETIME's offset moves its wall clock outside 0001-01-01 to 9999-12-31"
	}
	return ""
}

// DateTimeTicks is the instant of t in ticks since 0001-01-01T00:00:00Z and its offset from UTC in minutes, the two
// numbers a DATETIME holds. It refuses a time with a fraction finer than 100 nanoseconds, an offset that is no whole
// number of minutes or lies beyond ±14:00, and an instant or wall clock outside 0001-01-01 to 9999-12-31: a value
// that would change is never rounded; t.Round(100) or t.In(a zone) is the explicit conversion.
func DateTimeTicks(t time.Time) (utcTicks int64, offsetMinutes int16, err error) {
	_, offset := t.Zone()
	if offset%60 != 0 {
		return 0, 0, fmt.Errorf("mnemic: the offset %+ds of %s is no whole number of minutes, which a DATETIME keeps", offset, t)
	}
	if t.Nanosecond()%100 != 0 {
		return 0, 0, fmt.Errorf("mnemic: %s has a fraction finer than the 100 ns a DATETIME keeps; round it first", t.Format(time.RFC3339Nano))
	}
	seconds := t.Unix() + unixEpochSeconds
	if seconds < 0 || seconds > MaxTicks/TicksPerSecond {
		return 0, 0, fmt.Errorf("mnemic: %s lies outside 0001-01-01 to 9999-12-31", t)
	}
	ticks := seconds*TicksPerSecond + int64(t.Nanosecond()/100)
	if msg := checkDateTime(ticks, offset/60); msg != "" {
		return 0, 0, errors.New("mnemic: " + msg)
	}
	return ticks, int16(offset / 60), nil
}

// DateOnly is a calendar date, DATEONLY: a day of the proleptic Gregorian calendar from 0001-01-01 to 9999-12-31,
// held as its day number. It is comparable with ==; the zero DateOnly is 0001-01-01.
type DateOnly struct {
	day int32
}

// DateOnlyFromDayNumber is the date day days after 0001-01-01, refusing a day outside 0 to 3,652,058.
func DateOnlyFromDayNumber(day int32) (DateOnly, error) {
	if day < 0 || day > MaxDayNumber {
		return DateOnly{}, fmt.Errorf("mnemic: a DATEONLY's day number lies from 0 to %d, not %d", MaxDayNumber, day)
	}
	return DateOnly{day: day}, nil
}

// NewDateOnly is the date year-month-day, refusing a date that does not exist, such as February 30, or that lies
// outside years 1 to 9999.
func NewDateOnly(year int, month time.Month, day int) (DateOnly, error) {
	if year < 1 || year > 9999 {
		return DateOnly{}, fmt.Errorf("mnemic: a DATEONLY's year lies from 1 to 9999, not %d", year)
	}
	t := time.Date(year, month, day, 0, 0, 0, 0, time.UTC)
	if y, m, d := t.Date(); y != year || m != month || d != day {
		return DateOnly{}, fmt.Errorf("mnemic: %04d-%02d-%02d is no date", year, int(month), day)
	}
	return DateOnly{day: int32((t.Unix() + unixEpochSeconds) / 86_400)}, nil
}

// DateOnlyOf is the calendar date of t's wall clock in t's own location.
func DateOnlyOf(t time.Time) (DateOnly, error) {
	y, m, d := t.Date()
	return NewDateOnly(y, m, d)
}

// ParseDateOnly reads yyyy-MM-dd.
func ParseDateOnly(s string) (DateOnly, error) {
	t, err := time.Parse(time.DateOnly, s)
	if err != nil || len(s) != 10 {
		return DateOnly{}, fmt.Errorf("mnemic: %q is no date written yyyy-MM-dd", s)
	}
	return DateOnlyOf(t)
}

// DayNumber is the number of days since 0001-01-01.
func (d DateOnly) DayNumber() int32 {
	return d.day
}

// Date is the year, the month and the day of the month.
func (d DateOnly) Date() (year int, month time.Month, day int) {
	return d.Time(time.UTC).Date()
}

// Time is midnight at the start of the date in loc.
func (d DateOnly) Time(loc *time.Location) time.Time {
	y, m, day := time.Unix(int64(d.day)*86_400-unixEpochSeconds, 0).UTC().Date()
	return time.Date(y, m, day, 0, 0, 0, 0, loc)
}

// Compare orders two dates: -1, 0 or +1.
func (d DateOnly) Compare(other DateOnly) int {
	switch {
	case d.day < other.day:
		return -1
	case d.day > other.day:
		return 1
	}
	return 0
}

// String is yyyy-MM-dd.
func (d DateOnly) String() string {
	return d.Time(time.UTC).Format(time.DateOnly)
}

// MarshalText is yyyy-MM-dd.
func (d DateOnly) MarshalText() ([]byte, error) {
	return []byte(d.String()), nil
}

// UnmarshalText reads yyyy-MM-dd.
func (d *DateOnly) UnmarshalText(b []byte) error {
	parsed, err := ParseDateOnly(string(b))
	if err != nil {
		return err
	}
	*d = parsed
	return nil
}

// TimeOnly is a time of day, TIMEONLY: ticks of 100 nanoseconds since midnight, from 00:00 to 23:59:59.9999999. It is
// comparable with ==; the zero TimeOnly is midnight.
type TimeOnly struct {
	ticks int64
}

// TimeOnlyFromTicks is the time ticks × 100 ns after midnight, refusing ticks outside one day.
func TimeOnlyFromTicks(ticks int64) (TimeOnly, error) {
	if ticks < 0 || ticks >= TicksPerDay {
		return TimeOnly{}, fmt.Errorf("mnemic: a TIMEONLY's ticks lie from 0 to %d, not %d", int64(TicksPerDay-1), ticks)
	}
	return TimeOnly{ticks: ticks}, nil
}

// NewTimeOnly is hour:minute:second plus the ticks of 100 ns below the second, refusing a field outside its range.
func NewTimeOnly(hour, minute, second int, ticks int64) (TimeOnly, error) {
	if hour < 0 || hour > 23 || minute < 0 || minute > 59 || second < 0 || second > 59 || ticks < 0 || ticks >= TicksPerSecond {
		return TimeOnly{}, fmt.Errorf("mnemic: %02d:%02d:%02d and %d ticks is no time of day", hour, minute, second, ticks)
	}
	return TimeOnly{ticks: (int64(hour)*3600+int64(minute)*60+int64(second))*TicksPerSecond + ticks}, nil
}

// TimeOnlyOf is the time of day of t's wall clock, refusing a fraction finer than 100 ns.
func TimeOnlyOf(t time.Time) (TimeOnly, error) {
	if t.Nanosecond()%100 != 0 {
		return TimeOnly{}, fmt.Errorf("mnemic: %s has a fraction finer than the 100 ns a TIMEONLY keeps", t.Format(time.RFC3339Nano))
	}
	h, m, s := t.Clock()
	return NewTimeOnly(h, m, s, int64(t.Nanosecond()/100))
}

// ParseTimeOnly reads HH:mm, HH:mm:ss, or HH:mm:ss and a fraction of up to seven digits.
func ParseTimeOnly(s string) (TimeOnly, error) {
	bad := fmt.Errorf("mnemic: %q is no time of day written HH:mm:ss.fffffff", s)
	if len(s) != 5 && (len(s) < 8 || (len(s) > 8 && (s[8] != '.' || len(s) == 9 || len(s) > 16))) {
		return TimeOnly{}, bad
	}
	number := func(text string) (int, bool) {
		if text[0] < '0' || text[0] > '9' || text[1] < '0' || text[1] > '9' {
			return 0, false
		}
		return int(text[0]-'0')*10 + int(text[1]-'0'), true
	}
	h, ok1 := number(s[0:2])
	m, ok2 := number(s[3:5])
	sec, ok3 := 0, true
	if s[2] != ':' || !ok1 || !ok2 {
		return TimeOnly{}, bad
	}
	var ticks int64
	if len(s) > 5 {
		if s[5] != ':' {
			return TimeOnly{}, bad
		}
		sec, ok3 = number(s[6:8])
		if len(s) > 8 {
			fraction := s[9:]
			for i := range 7 {
				ticks *= 10
				if i < len(fraction) {
					c := fraction[i]
					if c < '0' || c > '9' {
						return TimeOnly{}, bad
					}
					ticks += int64(c - '0')
				}
			}
		}
	}
	if !ok3 {
		return TimeOnly{}, bad
	}
	t, err := NewTimeOnly(h, m, sec, ticks)
	if err != nil {
		return TimeOnly{}, bad
	}
	return t, nil
}

// Ticks is the number of 100 ns ticks since midnight.
func (t TimeOnly) Ticks() int64 {
	return t.ticks
}

// Duration is the time since midnight.
func (t TimeOnly) Duration() time.Duration {
	return time.Duration(t.ticks) * 100
}

// Clock is the hour, the minute and the second.
func (t TimeOnly) Clock() (hour, minute, second int) {
	seconds := int(t.ticks / TicksPerSecond)
	return seconds / 3600, seconds / 60 % 60, seconds % 60
}

// Compare orders two times of day: -1, 0 or +1.
func (t TimeOnly) Compare(other TimeOnly) int {
	switch {
	case t.ticks < other.ticks:
		return -1
	case t.ticks > other.ticks:
		return 1
	}
	return 0
}

// String is HH:mm:ss.fffffff, with all seven digits of the fraction.
func (t TimeOnly) String() string {
	h, m, s := t.Clock()
	return fmt.Sprintf("%02d:%02d:%02d.%07d", h, m, s, t.ticks%TicksPerSecond)
}

// MarshalText is HH:mm:ss.fffffff.
func (t TimeOnly) MarshalText() ([]byte, error) {
	return []byte(t.String()), nil
}

// UnmarshalText reads what ParseTimeOnly reads.
func (t *TimeOnly) UnmarshalText(b []byte) error {
	parsed, err := ParseTimeOnly(string(b))
	if err != nil {
		return err
	}
	*t = parsed
	return nil
}

// FormatDateTime writes a DATETIME as the kit and the server print it: ISO 8601 with seven fraction digits and the
// offset, such as 2024-06-15T10:30:45.1234567+02:00.
func FormatDateTime(t time.Time) string {
	return t.Format("2006-01-02T15:04:05.0000000-07:00")
}
