// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.io.Serial;
import java.math.BigDecimal;
import java.math.BigInteger;
import java.math.MathContext;

/**
 * The negative zero of {@code DECIMAL}, which {@link BigDecimal} cannot hold on its own.
 *
 * <p>A {@code DECIMAL} decodes as a {@link BigDecimal} with its scale, and a negative zero, such as {@code -0.00}, as
 * the instance {@link #negativeZero(int)} returns: a {@code BigDecimal} that is the zero of its scale in every
 * arithmetic, comparison, {@code equals} and {@code hashCode}, as MQL compares it equal to zero, and that keeps its
 * sign, so it prints as {@code -0.00} and binds as a parameter with its sign bit set. Every other {@code DECIMAL} value
 * is a plain {@code BigDecimal}.
 */
public final class Decimals {
    private static final int MAX_SCALE = 28;
    private static final NegativeZero[] NEGATIVE_ZEROS = new NegativeZero[MAX_SCALE + 1];

    static {
        for (int scale = 0; scale <= MAX_SCALE; scale++) {
            NEGATIVE_ZEROS[scale] = new NegativeZero(scale);
        }
    }

    private Decimals() {}

    /**
     * The negative zero of a scale, such as {@code -0.00} for scale 2.
     *
     * @param scale the scale, 0 to 28, the scales a {@code DECIMAL} has
     * @return the negative zero, which equals {@code BigDecimal.ZERO.setScale(scale)} but keeps its sign
     */
    public static BigDecimal negativeZero(int scale) {
        if (scale < 0 || scale > MAX_SCALE) {
            throw new IllegalArgumentException("A DECIMAL's scale is 0 to 28, not " + scale + ".");
        }
        return NEGATIVE_ZEROS[scale];
    }

    /** Whether a value is a negative zero that {@link #negativeZero(int)} made, or a {@code DECIMAL} decoded as one. */
    public static boolean isNegativeZero(BigDecimal value) {
        return value instanceof NegativeZero;
    }

    /**
     * A zero that keeps its sign. It is the zero of its scale for {@code BigDecimal}'s every operation; only its text
     * and its encoding as a parameter show the sign. Negating it, or taking its absolute value, gives the plain zero.
     */
    private static final class NegativeZero extends BigDecimal {
        @Serial
        private static final long serialVersionUID = 1L;

        NegativeZero(int scale) {
            super(BigInteger.ZERO, scale);
        }

        @Override
        public String toString() {
            return "-" + super.toString();
        }

        @Override
        public String toPlainString() {
            return "-" + super.toPlainString();
        }

        @Override
        public String toEngineeringString() {
            return "-" + super.toEngineeringString();
        }

        @Override
        public BigDecimal negate() {
            return BigDecimal.ZERO.setScale(scale());
        }

        @Override
        public BigDecimal negate(MathContext context) {
            return BigDecimal.ZERO.setScale(scale()).round(context);
        }

        @Override
        public BigDecimal abs() {
            return negate();
        }

        @Override
        public BigDecimal abs(MathContext context) {
            return negate(context);
        }

        @Override
        public boolean equals(Object other) {
            return super.equals(other);
        }

        @Override
        public int hashCode() {
            return super.hashCode();
        }

        @Serial
        private Object readResolve() {
            return negativeZero(scale());
        }
    }
}
