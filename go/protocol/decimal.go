// SPDX-License-Identifier: Apache-2.0

package protocol

import (
	"encoding/binary"
	"errors"
	"fmt"
	"math"
	"math/big"
	"math/bits"
)

// MaxDecimalScale is the largest scale a DECIMAL holds.
const MaxDecimalScale = 28

// Decimal is an exact DECIMAL (values.md#decimal): a 96-bit unsigned unscaled integer, a scale of 0 to 28 and a sign,
// exactly as the protocol carries it. The scale is part of the value, so 1.0 and 1.00 differ, and so does the sign of
// a zero, so -0.00 prints as -0.00; == compares the scale and the sign as the bytes do, and Cmp compares by value. No
// conversion passes a Decimal through a binary float. The zero Decimal is 0.
type Decimal struct {
	hi    uint32
	lo    uint64
	scale uint8
	neg   bool
}

var (
	errDecimalSyntax = errors.New("mnemic: a DECIMAL's text is no decimal number such as -12.50")
	errDecimalRange  = errors.New("mnemic: the value has no DECIMAL encoding: its unscaled integer is not below 2^96")
)

// mul10Add multiplies a 96-bit integer by 10 and adds a digit, reporting false on overflow.
func mul10Add(hi uint32, lo uint64, digit uint64) (uint32, uint64, bool) {
	carry, low := bits.Mul64(lo, 10)
	low, c := bits.Add64(low, digit, 0)
	carry += c
	high := uint64(hi)*10 + carry
	if high > math.MaxUint32 {
		return 0, 0, false
	}
	return uint32(high), low, true
}

// divmod divides a 96-bit integer by a divisor below 2^32.
func divmod(hi uint32, lo uint64, divisor uint64) (uint32, uint64, uint64) {
	qhi := uint64(hi) / divisor
	rem := uint64(hi) % divisor
	qlo, rem := bits.Div64(rem, lo, divisor)
	return uint32(qhi), qlo, rem
}

// ParseDecimal reads a decimal number exactly, keeping its scale: an optional sign, digits with an optional decimal
// point, and an optional exponent, such as "-12.50", ".5" or "1.5E-3" (0.0015). A value whose scale would pass 28 or
// whose unscaled integer is not below 2^96 is refused, never rounded.
func ParseDecimal(s string) (Decimal, error) {
	var d Decimal
	i := 0
	if i < len(s) && (s[i] == '+' || s[i] == '-') {
		d.neg = s[i] == '-'
		i++
	}
	digits, fraction, point := 0, 0, false
	for ; i < len(s); i++ {
		c := s[i]
		if c == '.' && !point {
			point = true
			continue
		}
		if c < '0' || c > '9' {
			break
		}
		var ok bool
		if d.hi, d.lo, ok = mul10Add(d.hi, d.lo, uint64(c-'0')); !ok {
			return Decimal{}, errDecimalRange
		}
		digits++
		if point {
			fraction++
		}
	}
	if digits == 0 {
		return Decimal{}, errDecimalSyntax
	}
	exponent := 0
	if i < len(s) && (s[i] == 'e' || s[i] == 'E') {
		i++
		negative := false
		if i < len(s) && (s[i] == '+' || s[i] == '-') {
			negative = s[i] == '-'
			i++
		}
		start := i
		for ; i < len(s) && s[i] >= '0' && s[i] <= '9'; i++ {
			if exponent > 100_000 {
				return Decimal{}, errDecimalSyntax
			}
			exponent = exponent*10 + int(s[i]-'0')
		}
		if i == start {
			return Decimal{}, errDecimalSyntax
		}
		if negative {
			exponent = -exponent
		}
	}
	if i != len(s) {
		return Decimal{}, errDecimalSyntax
	}
	scale := fraction - exponent
	if d.hi == 0 && d.lo == 0 && scale < 0 {
		scale = 0
	}
	for ; scale < 0; scale++ {
		var ok bool
		if d.hi, d.lo, ok = mul10Add(d.hi, d.lo, 0); !ok {
			return Decimal{}, errDecimalRange
		}
	}
	if scale > MaxDecimalScale {
		return Decimal{}, fmt.Errorf("mnemic: %q has %d digits after the point; a DECIMAL holds at most 28", s, scale)
	}
	d.scale = uint8(scale)
	return d, nil
}

// MustParseDecimal is ParseDecimal that panics on text it refuses, for constants.
func MustParseDecimal(s string) Decimal {
	d, err := ParseDecimal(s)
	if err != nil {
		panic(err)
	}
	return d
}

var maxDecimalMantissa = new(big.Int).Sub(new(big.Int).Lsh(big.NewInt(1), 96), big.NewInt(1))

// NewDecimal is the Decimal of unscaled × 10^-scale, refusing a scale outside 0 to 28 and a magnitude not below 2^96.
// A Decimal made from a negative unscaled integer is negative; a zero is positive.
func NewDecimal(unscaled *big.Int, scale int) (Decimal, error) {
	if scale < 0 || scale > MaxDecimalScale {
		return Decimal{}, fmt.Errorf("mnemic: a DECIMAL's scale lies from 0 to 28, not %d", scale)
	}
	magnitude := new(big.Int).Abs(unscaled)
	if magnitude.Cmp(maxDecimalMantissa) > 0 {
		return Decimal{}, errDecimalRange
	}
	words := magnitude.Bits()
	var lo, hi uint64
	if bits.UintSize == 64 {
		if len(words) > 0 {
			lo = uint64(words[0])
		}
		if len(words) > 1 {
			hi = uint64(words[1])
		}
	} else {
		var buf [12]byte
		magnitude.FillBytes(buf[:])
		hi = uint64(binary.BigEndian.Uint32(buf[0:4]))
		lo = binary.BigEndian.Uint64(buf[4:12])
	}
	return Decimal{hi: uint32(hi), lo: lo, scale: uint8(scale), neg: unscaled.Sign() < 0}, nil
}

// DecimalFromInt64 is v at scale 0.
func DecimalFromInt64(v int64) Decimal {
	if v < 0 {
		return Decimal{lo: uint64(-(v + 1)) + 1, neg: true}
	}
	return Decimal{lo: uint64(v)}
}

// Scale is the number of digits after the point, 0 to 28.
func (d Decimal) Scale() int {
	return int(d.scale)
}

// Signbit reports whether the sign bit is set, which it is for every negative value and for a negative zero.
func (d Decimal) Signbit() bool {
	return d.neg
}

// IsZero reports whether the value is zero, of either sign and any scale.
func (d Decimal) IsZero() bool {
	return d.hi == 0 && d.lo == 0
}

// Sign is -1, 0 or +1; a zero is 0 whatever its sign bit.
func (d Decimal) Sign() int {
	switch {
	case d.IsZero():
		return 0
	case d.neg:
		return -1
	}
	return 1
}

// Unscaled is the signed unscaled integer, so the value is Unscaled() × 10^-Scale(). A negative zero's is 0; Signbit
// keeps its sign.
func (d Decimal) Unscaled() *big.Int {
	var buf [12]byte
	binary.BigEndian.PutUint32(buf[0:4], d.hi)
	binary.BigEndian.PutUint64(buf[4:12], d.lo)
	v := new(big.Int).SetBytes(buf[:])
	if d.neg {
		v.Neg(v)
	}
	return v
}

// Rat is the value as an exact rational number.
func (d Decimal) Rat() *big.Rat {
	denominator := new(big.Int).Exp(big.NewInt(10), big.NewInt(int64(d.scale)), nil)
	return new(big.Rat).SetFrac(d.Unscaled(), denominator)
}

// Int64 is the value as an int64, refusing a value with a nonzero fraction or outside the int64 range.
func (d Decimal) Int64() (int64, error) {
	hi, lo := d.hi, d.lo
	for range d.scale {
		var rem uint64
		hi, lo, rem = divmod(hi, lo, 10)
		if rem != 0 {
			return 0, fmt.Errorf("mnemic: %s has a fraction, which an int64 cannot hold", d)
		}
	}
	if hi != 0 || lo > 1<<63 || (lo == 1<<63 && !d.neg) {
		return 0, fmt.Errorf("mnemic: %s is outside the int64 range", d)
	}
	if d.neg {
		return -int64(lo-1) - 1, nil
	}
	return int64(lo), nil
}

// Rescale is the same value at another scale: a larger scale appends zeros, and a smaller one drops trailing zeros;
// a value that would change, or whose unscaled integer would not fit 96 bits, is refused.
func (d Decimal) Rescale(scale int) (Decimal, error) {
	if scale < 0 || scale > MaxDecimalScale {
		return Decimal{}, fmt.Errorf("mnemic: a DECIMAL's scale lies from 0 to 28, not %d", scale)
	}
	out := d
	for out.Scale() < scale {
		var ok bool
		if out.hi, out.lo, ok = mul10Add(out.hi, out.lo, 0); !ok {
			return Decimal{}, errDecimalRange
		}
		out.scale++
	}
	for out.Scale() > scale {
		var rem uint64
		var hi uint32
		var lo uint64
		hi, lo, rem = divmod(out.hi, out.lo, 10)
		if rem != 0 {
			return Decimal{}, fmt.Errorf("mnemic: %s at scale %d would change its value", d, scale)
		}
		out.hi, out.lo = hi, lo
		out.scale--
	}
	return out, nil
}

// Neg is the value with its sign bit flipped, so the negation of 0.00 is -0.00.
func (d Decimal) Neg() Decimal {
	d.neg = !d.neg
	return d
}

// Cmp compares two values by value, -1, 0 or +1: 1.0 and 1.00 are equal, and so are -0 and 0.
func (d Decimal) Cmp(other Decimal) int {
	sa, sb := d.Sign(), other.Sign()
	if sa != sb {
		if sa < sb {
			return -1
		}
		return 1
	}
	if sa == 0 {
		return 0
	}
	return d.Rat().Cmp(other.Rat())
}

// String is the exact text, keeping the scale and a negative zero's sign, such as "-0.00" or "12.50".
func (d Decimal) String() string {
	b, _ := d.AppendText(nil)
	return string(b)
}

// AppendText appends the exact text.
func (d Decimal) AppendText(b []byte) ([]byte, error) {
	var digits [40]byte
	n := len(digits)
	hi, lo := d.hi, d.lo
	for {
		var rem uint64
		hi, lo, rem = divmod(hi, lo, 10)
		n--
		digits[n] = byte('0' + rem)
		if hi == 0 && lo == 0 {
			break
		}
	}
	for len(digits)-n <= int(d.scale) {
		n--
		digits[n] = '0'
	}
	if d.neg {
		b = append(b, '-')
	}
	text := digits[n:]
	if d.scale == 0 {
		return append(b, text...), nil
	}
	point := len(text) - int(d.scale)
	b = append(b, text[:point]...)
	b = append(b, '.')
	return append(b, text[point:]...), nil
}

// MarshalText is the exact text.
func (d Decimal) MarshalText() ([]byte, error) {
	return d.AppendText(nil)
}

// UnmarshalText reads the text ParseDecimal reads.
func (d *Decimal) UnmarshalText(b []byte) error {
	parsed, err := ParseDecimal(string(b))
	if err != nil {
		return err
	}
	*d = parsed
	return nil
}

// appendDecimal writes the 16 bytes of a DECIMAL.
func appendDecimal(b []byte, d Decimal) []byte {
	b = binary.LittleEndian.AppendUint32(b, uint32(d.lo))
	b = binary.LittleEndian.AppendUint32(b, uint32(d.lo>>32))
	b = binary.LittleEndian.AppendUint32(b, d.hi)
	flags := uint32(d.scale) << 16
	if d.neg {
		flags |= 1 << 31
	}
	return binary.LittleEndian.AppendUint32(b, flags)
}

const decimalReservedBits = 0x7F00FFFF

// decodeDecimal reads 16 bytes, refusing a reserved flag bit and a scale above 28.
func decodeDecimal(b []byte) (Decimal, string) {
	flags := binary.LittleEndian.Uint32(b[12:16])
	if flags&decimalReservedBits != 0 {
		return Decimal{}, "a DECIMAL sets a reserved flag bit"
	}
	scale := uint8(flags >> 16)
	if scale > MaxDecimalScale {
		return Decimal{}, fmt.Sprintf("a DECIMAL has the scale %d, above 28", scale)
	}
	lo := uint64(binary.LittleEndian.Uint32(b[0:4])) | uint64(binary.LittleEndian.Uint32(b[4:8]))<<32
	return Decimal{hi: binary.LittleEndian.Uint32(b[8:12]), lo: lo, scale: scale, neg: flags>>31 == 1}, ""
}
