// SPDX-License-Identifier: Apache-2.0

package protocol_test

import (
	"encoding/hex"
	"errors"
	"math"
	"math/big"
	"math/rand/v2"
	"testing"
	"time"

	"mnemic.io/go/protocol"
)

// TestDateTimeRoundTripsEveryOffset holds that a DATETIME decodes into a time.Time that encodes back to the same
// ticks and offset, for every offset from -14:00 to +14:00, at both ends of the range and at random ticks of 100 ns.
func TestDateTimeRoundTripsEveryOffset(t *testing.T) {
	rng := rand.New(rand.NewPCG(1, 2))
	check := func(ticks int64, offset int16) {
		tm, err := protocol.TimeFromTicks(ticks, offset)
		if err != nil {
			t.Fatalf("%d %d: %v", ticks, offset, err)
		}
		gotTicks, gotOffset, err := protocol.DateTimeTicks(tm)
		if err != nil || gotTicks != ticks || gotOffset != offset {
			t.Fatalf("%d %+d decoded to %s, which encodes to %d %+d (%v)", ticks, offset, tm, gotTicks, gotOffset, err)
		}
		if _, zone := tm.Zone(); zone != int(offset)*60 {
			t.Fatalf("%d %+d decoded into a zone of %d s", ticks, offset, zone)
		}
	}
	for offset := int16(-protocol.MaxOffsetMinutes); offset <= protocol.MaxOffsetMinutes; offset++ {
		shift := int64(offset) * 60 * protocol.TicksPerSecond
		low, high := max(0, -shift), min(int64(protocol.MaxTicks), protocol.MaxTicks-shift)
		check(low, offset)
		check(high, offset)
		for range 64 {
			check(low+rng.Int64N(high-low+1), offset)
		}
	}
}

func TestDateTimeRefusesWhatItCannotHold(t *testing.T) {
	refused := map[string]time.Time{
		"a nanosecond below 100 ns":  time.Date(2024, 1, 1, 0, 0, 0, 150, time.UTC),
		"an offset of seconds":       time.Date(2024, 1, 1, 0, 0, 0, 0, time.FixedZone("LMT", 4212)),
		"an offset beyond 14 hours":  time.Date(2024, 1, 1, 0, 0, 0, 0, time.FixedZone("", 15*3600)),
		"year 0":                     time.Date(0, 12, 31, 23, 0, 0, 0, time.UTC),
		"year 10000":                 time.Date(10000, 1, 1, 0, 0, 0, 0, time.UTC),
		"a wall clock before year 1": time.Date(1, 1, 1, 0, 0, 0, 0, time.UTC).In(time.FixedZone("", -60)),
	}
	for name, tm := range refused {
		if _, _, err := protocol.DateTimeTicks(tm); err == nil {
			t.Errorf("%s: %s was accepted", name, tm)
		}
		if _, err := protocol.AppendValue(nil, tm); err == nil {
			t.Errorf("%s: %s was bound", name, tm)
		}
	}
	for _, bad := range [][2]int64{{-1, 0}, {protocol.MaxTicks + 1, 0}, {0, 841}, {0, -1}, {protocol.MaxTicks, 1}} {
		if _, err := protocol.TimeFromTicks(bad[0], int16(bad[1])); err == nil {
			t.Errorf("%v was accepted", bad)
		}
	}
}

func TestDecimalTextRoundTrips(t *testing.T) {
	for _, text := range []string{"0", "-0", "-0.00", "1.0", "1.00", "12.50", "-12.345", "0.0000000000000000000000000001",
		"79228162514264337593543950335", "-79228162514264337593543950335", "123456789.123456789", "7.9228162514264337593543950335"} {
		d, err := protocol.ParseDecimal(text)
		if err != nil {
			t.Fatalf("%s: %v", text, err)
		}
		if d.String() != text {
			t.Errorf("%s printed as %s", text, d)
		}
	}
	for text, want := range map[string]string{"+5": "5", ".5": "0.5", "5.": "5", "1.5E-3": "0.0015", "1E+2": "100", "2.50e1": "25.0", "0E+9": "0"} {
		d, err := protocol.ParseDecimal(text)
		if err != nil || d.String() != want {
			t.Errorf("%s: %v %v, want %s", text, d, err, want)
		}
	}
	for _, text := range []string{"", "-", ".", "1.2.3", "1e", "0x10", "1,5", " 1", "NaN", "Infinity", "79228162514264337593543950336",
		"0.00000000000000000000000000001", "1E+29", "1E-29"} {
		if d, err := protocol.ParseDecimal(text); err == nil {
			t.Errorf("%q was read as %s", text, d)
		}
	}
}

func TestDecimalComparesByValueAndEqualsByBytes(t *testing.T) {
	one, oneZero := protocol.MustParseDecimal("1"), protocol.MustParseDecimal("1.00")
	if one == oneZero || one.Cmp(oneZero) != 0 {
		t.Fatal("1 and 1.00 are equal by value and differ by bytes")
	}
	zero, negativeZero := protocol.MustParseDecimal("0.00"), protocol.MustParseDecimal("-0.00")
	if zero == negativeZero || zero.Cmp(negativeZero) != 0 || !negativeZero.Signbit() || negativeZero.Sign() != 0 {
		t.Fatal("-0.00 keeps its sign bit and equals 0.00 by value")
	}
	if protocol.MustParseDecimal("-1.5").Cmp(protocol.MustParseDecimal("-1.49")) != -1 {
		t.Fatal("-1.5 is below -1.49")
	}
	if got, err := protocol.MustParseDecimal("-9223372036854775808").Int64(); err != nil || got != math.MinInt64 {
		t.Fatalf("Int64 of the minimum: %d %v", got, err)
	}
	if _, err := protocol.MustParseDecimal("9223372036854775808").Int64(); err == nil {
		t.Fatal("Int64 accepted a value above the int64 range")
	}
	if _, err := protocol.MustParseDecimal("1.5").Int64(); err == nil {
		t.Fatal("Int64 accepted a fraction")
	}
	if d, err := protocol.MustParseDecimal("1.50").Rescale(1); err != nil || d.String() != "1.5" {
		t.Fatalf("1.50 at scale 1: %v %v", d, err)
	}
	if _, err := protocol.MustParseDecimal("1.55").Rescale(1); err == nil {
		t.Fatal("Rescale rounded")
	}
	unscaled, _ := new(big.Int).SetString("-79228162514264337593543950335", 10)
	if d, err := protocol.NewDecimal(unscaled, 28); err != nil || d.String() != "-7.9228162514264337593543950335" || d.Unscaled().Cmp(unscaled) != 0 {
		t.Fatalf("NewDecimal: %v %v", d, err)
	}
	if _, err := protocol.NewDecimal(new(big.Int).Lsh(big.NewInt(1), 96), 0); err == nil {
		t.Fatal("NewDecimal accepted 2^96")
	}
	if protocol.DecimalFromInt64(math.MinInt64).String() != "-9223372036854775808" {
		t.Fatal("DecimalFromInt64 of the minimum")
	}
	if r := protocol.MustParseDecimal("-12.50").Rat(); r.Cmp(big.NewRat(-25, 2)) != 0 {
		t.Fatalf("Rat of -12.50 is %v", r)
	}
}

func TestCalendarTypes(t *testing.T) {
	d, err := protocol.NewDateOnly(2024, time.February, 29)
	if err != nil || d.DayNumber() != 738_944 || d.String() != "2024-02-29" {
		t.Fatalf("2024-02-29: %v %d %v", d, d.DayNumber(), err)
	}
	if _, err := protocol.NewDateOnly(2023, time.February, 29); err == nil {
		t.Fatal("2023-02-29 was accepted")
	}
	if _, err := protocol.ParseDateOnly("10000-01-01"); err == nil {
		t.Fatal("year 10000 was accepted")
	}
	if last, _ := protocol.DateOnlyFromDayNumber(protocol.MaxDayNumber); last.String() != "9999-12-31" {
		t.Fatalf("the last day is %s", last)
	}
	if _, err := protocol.DateOnlyFromDayNumber(protocol.MaxDayNumber + 1); err == nil {
		t.Fatal("a day past 9999-12-31 was accepted")
	}
	for text, ticks := range map[string]int64{"10:30": 378_000_000_000, "00:00:00": 0, "23:59:59.9999999": protocol.TicksPerDay - 1, "12:34:56.7890123": 452_967_890_123, "01:02:03.5": 37_235_000_000} {
		tod, err := protocol.ParseTimeOnly(text)
		if err != nil || tod.Ticks() != ticks {
			t.Errorf("%s: %d %v, want %d", text, tod.Ticks(), err, ticks)
		}
	}
	for _, text := range []string{"24:00", "12:60", "1:00", "12:00:00.", "12:00:00.12345678", "12-00", "12:00:61"} {
		if _, err := protocol.ParseTimeOnly(text); err == nil {
			t.Errorf("%q was accepted", text)
		}
	}
	if _, err := protocol.TimeOnlyOf(time.Date(1, 1, 1, 1, 0, 0, 50, time.UTC)); err == nil {
		t.Fatal("a time of day below 100 ns was accepted")
	}
	for _, text := range []string{"0192f0c4-7a3e-7b21-9c4d-5e6f708192a3", "0192F0C4-7A3E-7B21-9C4D-5E6F708192A3", "{0192f0c4-7a3e-7b21-9c4d-5e6f708192a3}",
		"urn:uuid:0192f0c4-7a3e-7b21-9c4d-5e6f708192a3", "0192f0c47a3e7b219c4d5e6f708192a3"} {
		u, err := protocol.ParseUUID(text)
		if err != nil || u.String() != "0192f0c4-7a3e-7b21-9c4d-5e6f708192a3" || u[0] != 0x01 || u[15] != 0xa3 {
			t.Errorf("%s: %v %v", text, u, err)
		}
	}
	for _, text := range []string{"0192f0c4-7a3e-7b21-9c4d-5e6f708192a", "0192f0c4+7a3e-7b21-9c4d-5e6f708192a3", "zz92f0c47a3e7b219c4d5e6f708192a3"} {
		if _, err := protocol.ParseUUID(text); err == nil {
			t.Errorf("%q was accepted", text)
		}
	}
}

type orderID int32
type label string
type stdUUID [16]byte

// TestBindingRules holds that a value's Go type alone decides its tag.
func TestBindingRules(t *testing.T) {
	i32 := int32(7)
	var nilPointer *int32
	cases := []struct {
		name  string
		value any
		tag   protocol.Tag
		bytes string
	}{
		{"nil", nil, protocol.TagNull, ""},
		{"a nil pointer", nilPointer, protocol.TagNull, ""},
		{"a nil []byte", []byte(nil), protocol.TagNull, ""},
		{"an empty []byte", []byte{}, protocol.TagBytes, "00000000"},
		{"a pointer", &i32, protocol.TagInt32, "07000000"},
		{"bool", true, protocol.TagBool, "01"},
		{"int8", int8(-1), protocol.TagInt8, "ff"},
		{"int16", int16(300), protocol.TagInt16, "2c01"},
		{"int32", int32(7), protocol.TagInt32, "07000000"},
		{"int64", int64(-2), protocol.TagInt64, "feffffffffffffff"},
		{"int", 5, protocol.TagInt64, "0500000000000000"},
		{"uint8", uint8(255), protocol.TagInt16, "ff00"},
		{"uint16", uint16(65535), protocol.TagInt32, "ffff0000"},
		{"uint32", uint32(math.MaxUint32), protocol.TagInt64, "ffffffff00000000"},
		{"uint64", uint64(math.MaxUint64), protocol.TagDecimal, "ffffffffffffffff0000000000000000"},
		{"uint", uint(1), protocol.TagDecimal, "01000000000000000000000000000000"},
		{"float32", float32(0.1), protocol.TagFloat64, "000000a09999b93f"},
		{"float64", 1.5, protocol.TagFloat64, "000000000000f83f"},
		{"string", "hi", protocol.TagString, "020000006869"},
		{"a named integer", orderID(7), protocol.TagInt32, "07000000"},
		{"a named string", label("hi"), protocol.TagString, "020000006869"},
		{"a [16]byte array", stdUUID{0x01, 0x92}, protocol.TagGUID, "01920000000000000000000000000000"},
		{"a VECTOR", []float32{0.25, -1}, protocol.TagVector, "020000000000803e000080bf"},
		{"a time.Time", time.Date(2024, 6, 15, 10, 0, 0, 0, time.FixedZone("", 7200)), protocol.TagDateTime, "0080b627118ddc087800"},
	}
	for _, c := range cases {
		b, err := protocol.AppendValue(nil, c.value)
		if err != nil {
			t.Errorf("%s: %v", c.name, err)
			continue
		}
		if protocol.Tag(b[0]) != c.tag || hex.EncodeToString(b[1:]) != c.bytes {
			t.Errorf("%s: tag %d bytes %x, want %d %s", c.name, b[0], b[1:], c.tag, c.bytes)
		}
	}
	refused := map[string]any{
		"invalid UTF-8":          string([]byte{0xff}),
		"an encoded surrogate":   string([]byte{0xed, 0xa0, 0x80}),
		"a map":                  map[string]any{"a": 1},
		"a slice of strings":     []string{"a"},
		"a struct":               struct{ A int }{1},
		"an empty VECTOR":        []float32{},
		"a NaN component":        []float32{float32(math.NaN())},
		"an infinite component":  []float32{float32(math.Inf(1))},
		"a pinned reference":     protocol.PinnedReference{Key: int32(1), Revision: 1},
		"a uintptr":              uintptr(1),
		"a complex number":       complex(1, 2),
		"a channel":              make(chan int),
		"a time below 100 ns":    time.Date(2024, 1, 1, 0, 0, 0, 1, time.UTC),
		"an Object":              protocol.Object{},
		"a VECTOR too long":      make([]float32, protocol.MaxVectorDimensions+1),
		"a float64 slice":        []float64{1},
		"a pointer to a map":     &map[string]int{},
		"a function":             func() {},
		"an array of 15 bytes":   [15]byte{},
		"an array of 16 int8":    [16]int8{},
		"a pointer to a pointer": func() any { p := &i32; return &p }(),
	}
	for name, value := range refused {
		if name == "a pointer to a pointer" {
			// A pointer to a pointer binds as what it points at.
			if _, err := protocol.AppendValue(nil, value); err != nil {
				t.Errorf("%s: %v", name, err)
			}
			continue
		}
		_, err := protocol.AppendValue(nil, value)
		var be *protocol.BindingError
		if !errors.As(err, &be) {
			t.Errorf("%s was bound: %v", name, err)
		}
	}
}

func TestParametersRefuseADuplicateAndALongName(t *testing.T) {
	long := make([]byte, 256)
	for i := range long {
		long[i] = 'a'
	}
	for name, params := range map[string][]protocol.Parameter{
		"a name twice":        {{Name: "a", Value: 1}, {Name: "a", Value: 2}},
		"a name of 256 bytes": {{Name: string(long), Value: 1}},
		"a name not UTF-8":    {{Name: string([]byte{0xff}), Value: 1}},
	} {
		if _, err := protocol.AppendExecuteMql(nil, 1, protocol.ExecuteMql{MQL: "FROM [A].[B]", Params: params}); err == nil {
			t.Errorf("%s was accepted", name)
		}
	}
	if _, err := protocol.AppendExecuteMql(nil, 1, protocol.ExecuteMql{MQL: string([]byte{0xff})}); err == nil {
		t.Error("statement text that is not UTF-8 was accepted")
	}
	for _, page := range []protocol.Page{{Offset: -1, Limit: 1}, {Offset: 0, Limit: 0}} {
		if _, err := protocol.AppendExecuteMql(nil, 1, protocol.ExecuteMql{MQL: "FROM [A].[B]", Options: protocol.RequestOptions{Page: &page}}); err == nil {
			t.Errorf("the page %+v was accepted", page)
		}
	}
}

// TestNames holds the comparison of names without regard to case and the white space of the protocol pages.
func TestNames(t *testing.T) {
	same := [][2]string{{"ǆ", "ǅ"}, {"ǅ", "Ǆ"}, {"ς", "σ"}, {"σ", "Σ"}, {"straße", "STRAßE"}, {"Id", "ID"}, {"ᾀ", "ᾈ"}}
	for _, pair := range same {
		if !protocol.SameName(pair[0], pair[1]) {
			t.Errorf("%q and %q are the same name", pair[0], pair[1])
		}
	}
	differ := [][2]string{{"ı", "i"}, {"ı", "I"}, {"ſ", "s"}, {"ſ", "S"}, {"K", "k"}, {"ß", "SS"}, {"İ", "i"}, {"é", "é"}}
	for _, pair := range differ {
		if protocol.SameName(pair[0], pair[1]) {
			t.Errorf("%q and %q are different names", pair[0], pair[1])
		}
	}
	for _, blank := range []string{"", " ", "\t\n\v\f\r", "\u0085\u00a0\u1680\u2000\u200a\u2028\u2029\u202f\u205f\u3000"} {
		if !protocol.IsBlank(blank) {
			t.Errorf("%q is blank", blank)
		}
	}
	for _, text := range []string{"\u001c", "\u001f", "\u180e", "\u200b", "\ufeff", " a "} {
		if protocol.IsBlank(text) {
			t.Errorf("%q is not blank", text)
		}
	}
}
