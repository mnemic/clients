// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotEquals;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.protocol.Parameters;
import io.mnemic.client.internal.protocol.Values;
import io.mnemic.client.internal.protocol.WireReader;
import io.mnemic.client.internal.protocol.WireWriter;
import io.mnemic.client.testing.Kit;
import java.math.BigDecimal;
import java.math.BigInteger;
import java.time.Instant;
import java.time.LocalDate;
import java.time.LocalDateTime;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.time.OffsetTime;
import java.time.ZoneId;
import java.time.ZoneOffset;
import java.time.ZonedDateTime;
import java.util.List;
import java.util.Map;
import java.util.stream.Stream;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.MethodSource;

/**
 * Exact values: each Java type holds every value of its MQL type and binds back to the same bytes; a value the type
 * cannot hold exactly is refused before anything is sent; the type follows the Java class, never the value.
 */
class ValuesTest {
    private static byte[] bind(Object value) {
        WireWriter writer = new WireWriter();
        Parameters.write(writer, value);
        return writer.toByteArray();
    }

    private static Object roundTrip(Object value) {
        byte[] written = bind(value);
        WireReader reader = new WireReader(written, 1, written.length, "A parameter");
        Object decoded = Parameters.read(reader, written[0] & 0xFF, "A parameter");
        reader.finish();
        return decoded;
    }

    @Test
    void theTagFollowsTheClassNeverTheValue() {
        assertEquals(2, bind(1)[0]);
        assertEquals(2, bind(Integer.MAX_VALUE)[0]);
        assertEquals(3, bind(1L)[0]);
        assertEquals(12, bind((byte) 1)[0]);
        assertEquals(13, bind((short) 1)[0]);
        assertEquals(4, bind(1.0)[0]);
        assertEquals(4, bind(1.5f)[0]);
        assertEquals(11, bind(BigInteger.ONE)[0]);
        assertEquals(11, bind(BigDecimal.ONE)[0]);
        assertEquals(7, bind(Instant.EPOCH)[0]);
        assertEquals(0, bind(null)[0]);
    }

    @Test
    void aFloatBindsAsTheDoubleOfTheSameValue() {
        // The values page: the FLOAT32 nearest 0.1 is sent as the FLOAT64 0.10000000149011612.
        assertEquals("0000" + "00a0" + "9999" + "b93f", Kit.hex(java.util.Arrays.copyOfRange(bind(0.1f), 1, 9)));
    }

    static Stream<Object> refused() {
        return Stream.of(
                LocalDateTime.of(2024, 1, 1, 0, 0),
                ZonedDateTime.of(2024, 1, 1, 0, 0, 0, 0, ZoneId.of("Europe/Stockholm")),
                OffsetTime.of(10, 0, 0, 0, ZoneOffset.UTC),
                Map.of("a", 1),
                List.of(1),
                new PinnedReference(1, 1),
                'c',
                java.time.DayOfWeek.MONDAY,
                new Object(),
                "lone \uD800 surrogate",
                new float[0],
                new float[] {Float.NaN},
                new float[32_769],
                new BigDecimal("1E-29"),
                new BigDecimal(BigInteger.ONE.shiftLeft(96)),
                BigInteger.ONE.shiftLeft(96),
                OffsetDateTime.of(2024, 1, 1, 0, 0, 0, 1, ZoneOffset.UTC),
                OffsetDateTime.of(2024, 1, 1, 0, 0, 0, 0, ZoneOffset.ofTotalSeconds(30)),
                OffsetDateTime.of(2024, 1, 1, 0, 0, 0, 0, ZoneOffset.ofHours(15)),
                OffsetDateTime.of(1, 1, 1, 0, 0, 0, 0, ZoneOffset.ofHours(1)),
                OffsetDateTime.of(9999, 12, 31, 23, 0, 0, 0, ZoneOffset.ofHours(-2)),
                OffsetDateTime.of(10000, 1, 1, 0, 0, 0, 0, ZoneOffset.UTC),
                LocalDate.of(10000, 1, 1),
                LocalDate.of(0, 12, 31),
                LocalTime.of(0, 0, 0, 50));
    }

    @ParameterizedTest
    @MethodSource("refused")
    void aValueNoTagCarriesExactlyIsRefusedBeforeItIsSent(Object value) {
        assertThrows(IllegalArgumentException.class, () -> bind(value));
    }

    static Stream<OffsetDateTime> dateTimes() {
        return Stream.of(
                OffsetDateTime.of(1, 1, 1, 0, 0, 0, 0, ZoneOffset.UTC),
                OffsetDateTime.of(1, 1, 1, 14, 0, 0, 0, ZoneOffset.ofHours(14)),
                OffsetDateTime.of(9999, 12, 31, 23, 59, 59, 999_999_900, ZoneOffset.UTC),
                OffsetDateTime.of(9999, 12, 31, 9, 59, 59, 999_999_900, ZoneOffset.ofHours(-14)),
                OffsetDateTime.of(2024, 6, 15, 10, 30, 45, 123_456_700, ZoneOffset.ofHoursMinutes(-8, -30)),
                OffsetDateTime.of(1970, 1, 1, 0, 0, 0, 100, ZoneOffset.ofHoursMinutes(5, 45)));
    }

    @ParameterizedTest
    @MethodSource("dateTimes")
    void anOffsetDateTimeHoldsEveryDateTimeExactly(OffsetDateTime value) {
        Object decoded = roundTrip(value);
        assertEquals(value, decoded);
        assertEquals(value.getOffset(), ((OffsetDateTime) decoded).getOffset());
        assertEquals(value.getNano(), ((OffsetDateTime) decoded).getNano());
    }

    @Test
    void theRangeOfEveryTemporalTypeIsTheMqlTypes() {
        assertEquals(LocalDate.of(1, 1, 1), roundTrip(LocalDate.of(1, 1, 1)));
        assertEquals(LocalDate.of(9999, 12, 31), roundTrip(LocalDate.of(9999, 12, 31)));
        assertEquals(LocalTime.MIDNIGHT, roundTrip(LocalTime.MIDNIGHT));
        assertEquals(LocalTime.of(23, 59, 59, 999_999_900), roundTrip(LocalTime.of(23, 59, 59, 999_999_900)));
        assertEquals(Values.MAX_TICKS, Values.ticksOf(Instant.parse("9999-12-31T23:59:59.9999999Z"), "A DATETIME"));
    }

    @Test
    void aNegativeZeroDecimalKeepsItsSignAndIsZero() {
        BigDecimal negativeZero = Decimals.negativeZero(2);
        assertEquals("-0.00", negativeZero.toString());
        assertEquals("-0.00", negativeZero.toPlainString());
        assertEquals(BigDecimal.ZERO.setScale(2), negativeZero);
        assertEquals(negativeZero, BigDecimal.ZERO.setScale(2));
        assertEquals(BigDecimal.ZERO.setScale(2).hashCode(), negativeZero.hashCode());
        assertEquals(0, negativeZero.signum());
        assertEquals("0.00", negativeZero.negate().toString());
        assertEquals("1.00", negativeZero.add(BigDecimal.ONE).toString());
        assertTrue(Decimals.isNegativeZero(negativeZero));
        assertSame(negativeZero, Decimals.negativeZero(2));
        assertEquals(
                "00000000" + "00000000" + "00000000" + "00000280",
                Kit.hex(java.util.Arrays.copyOfRange(bind(negativeZero), 1, 17)));
        assertTrue(Decimals.isNegativeZero((BigDecimal) roundTrip(negativeZero)));
        assertEquals("0.00", roundTrip(new BigDecimal("0.00")).toString());
        assertNotEquals(Decimals.negativeZero(1), Decimals.negativeZero(2));
        assertThrows(IllegalArgumentException.class, () -> Decimals.negativeZero(29));
    }

    @Test
    void aDecimalKeepsItsScaleAndAPositiveExponentBecomesScaleZero() {
        assertEquals("1.00", roundTrip(new BigDecimal("1.00")).toString());
        assertEquals("1000", roundTrip(new BigDecimal("1E+3")).toString());
        BigDecimal largest = new BigDecimal(BigInteger.ONE.shiftLeft(96).subtract(BigInteger.ONE));
        assertEquals(largest, roundTrip(largest));
        assertEquals(largest.negate(), roundTrip(largest.negate()));
    }
}
