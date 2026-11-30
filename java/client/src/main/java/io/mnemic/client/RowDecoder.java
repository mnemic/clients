// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

/**
 * Turns a row into a value of the application's own type, such as a record {@code mnemic-codegen} wrote or one written
 * by hand with {@link RecordDecoder}. {@link Rows#toList(RowDecoder)}, {@link Rows#stream(RowDecoder)} and
 * {@link Outcome#rows(RowDecoder)} decode every row with one.
 *
 * @param <T> the type a row becomes
 */
@FunctionalInterface
public interface RowDecoder<T> {
    /**
     * The value a row holds.
     *
     * @throws ShapeException when the row has another shape than the type: a column missing or extra, or a value of
     *     another type
     */
    T decode(Row row);
}
