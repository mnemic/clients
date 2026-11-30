// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.fuzz;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.Decimals;
import io.mnemic.client.internal.protocol.Parameters;
import io.mnemic.client.internal.protocol.Values;
import io.mnemic.client.internal.protocol.WireReader;
import io.mnemic.client.internal.protocol.WireWriter;
import io.mnemic.client.testing.KitValues;
import java.math.BigDecimal;
import java.math.BigInteger;
import java.time.LocalDate;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.time.ZoneOffset;
import java.util.UUID;
import net.jqwik.api.Arbitraries;
import net.jqwik.api.Arbitrary;
import net.jqwik.api.Combinators;
import net.jqwik.api.ForAll;
import net.jqwik.api.Property;
import net.jqwik.api.Provide;

/**
 * Every value a parameter binds encodes and decodes back to the same value of the same type, with nothing lost: the
 * scale and the sign of a zero of a DECIMAL, the ticks and the offset of a DATETIME, the bits of a float.
 */
class ParameterRoundTripTest {
    private static Object roundTrip(Object value) {
        WireWriter writer = new WireWriter();
        Parameters.write(writer, value);
        byte[] written = writer.toByteArray();
        WireReader reader = new WireReader(written, 1, written.length, "A parameter");
        Object decoded = Parameters.read(reader, written[0] & 0xFF, "A parameter");
        reader.finish();
        return decoded;
    }

    @Property
    void integersKeepTheirWidth(@ForAll byte int8, @ForAll short int16, @ForAll int int32, @ForAll long int64) {
        assertEquals(int8, roundTrip(int8));
        assertEquals(int16, roundTrip(int16));
        assertEquals(int32, roundTrip(int32));
        assertEquals(int64, roundTrip(int64));
    }

    @Property
    void aDoubleKeepsItsBits(@ForAll long bits) {
        double value = Double.longBitsToDouble(bits);
        Object decoded = roundTrip(value);
        assertTrue(KitValues.sameValue(value, decoded));
        if (!Double.isNaN(value)) {
            assertEquals(bits, Double.doubleToRawLongBits((Double) decoded));
        }
    }

    @Property
    void aFloatBindsAsTheDoubleOfTheSameValue(@ForAll int bits) {
        float value = Float.intBitsToFloat(bits);
        Object decoded = roundTrip(value);
        assertTrue(KitValues.sameValue((double) value, decoded));
    }

    @Provide
    Arbitrary<BigDecimal> decimals() {
        Arbitrary<BigInteger> mantissas = Arbitraries.bigIntegers()
                .between(
                        BigInteger.ONE.shiftLeft(96).subtract(BigInteger.ONE).negate(),
                        BigInteger.ONE.shiftLeft(96).subtract(BigInteger.ONE));
        Arbitrary<BigDecimal> values = Combinators.combine(
                        mantissas, Arbitraries.integers().between(0, 28))
                .as(BigDecimal::new);
        return Arbitraries.oneOf(values, Arbitraries.integers().between(0, 28).map(Decimals::negativeZero));
    }

    @Property
    void aDecimalKeepsItsScaleAndTheSignOfAZero(@ForAll("decimals") BigDecimal value) {
        Object decoded = roundTrip(value);
        assertTrue(KitValues.sameValue(value, decoded), () -> value + " came back as " + decoded);
        assertEquals(value.toString(), decoded.toString());
    }

    @Provide
    Arbitrary<OffsetDateTime> dateTimes() {
        return Combinators.combine(
                        Arbitraries.longs().between(0, Values.MAX_TICKS),
                        Arbitraries.integers().between(-840, 840))
                .as((ticks, minutes) -> Values.instantOf(ticks).atOffset(ZoneOffset.ofTotalSeconds(minutes * 60)))
                .filter(value -> {
                    long local =
                            value.toLocalDateTime().toInstant(ZoneOffset.UTC).getEpochSecond();
                    return local >= -62_135_596_800L && local <= 253_402_300_799L;
                });
    }

    @Property
    void aDateTimeKeepsItsTicksAndOffset(@ForAll("dateTimes") OffsetDateTime value) {
        Object decoded = roundTrip(value);
        assertEquals(value, decoded);
        assertEquals(value.getOffset(), ((OffsetDateTime) decoded).getOffset());
    }

    @Property
    void aDateRoundTrips(@ForAll("days") int day) {
        LocalDate value = LocalDate.ofEpochDay(day - (long) Values.UNIX_EPOCH_DAY);
        assertEquals(value, roundTrip(value));
    }

    @Provide
    Arbitrary<Integer> days() {
        return Arbitraries.integers().between(0, Values.MAX_DAY);
    }

    @Property
    void aTimeKeepsItsTicks(@ForAll("timeTicks") long ticks) {
        LocalTime value = LocalTime.ofNanoOfDay(ticks * 100);
        assertEquals(value, roundTrip(value));
    }

    @Provide
    Arbitrary<Long> timeTicks() {
        return Arbitraries.longs().between(0, Values.MAX_TIME_TICKS);
    }

    @Property
    void textBytesGuidsAndVectorsRoundTrip(
            @ForAll String text,
            @ForAll byte[] bytes,
            @ForAll long high,
            @ForAll long low,
            @ForAll("vectors") float[] vector) {
        boolean wellFormed = text.codePoints().noneMatch(point -> point >= 0xD800 && point <= 0xDFFF);
        if (wellFormed) {
            assertEquals(text, roundTrip(text));
        }
        assertTrue(KitValues.sameValue(bytes, roundTrip(bytes)));
        UUID guid = new UUID(high, low);
        assertEquals(guid, roundTrip(guid));
        assertTrue(KitValues.sameValue(vector, roundTrip(vector)));
    }

    @Provide
    Arbitrary<float[]> vectors() {
        return Arbitraries.floats()
                .filter(Float::isFinite)
                .array(float[].class)
                .ofMinSize(1)
                .ofMaxSize(64);
    }
}
