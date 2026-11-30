// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import org.jspecify.annotations.Nullable;

/**
 * The work of a transaction function: statements run through the transaction it is given. It may run more than once,
 * so effects outside the database belong after the function returns, and it re-reads what it decides on.
 *
 * @param <T> what the work returns
 */
@FunctionalInterface
public interface TransactionWork<T extends @Nullable Object> {
    /**
     * Runs the work in a transaction, which the function commits once the work returned and every statement of it
     * succeeded; an exception the work throws rolls the transaction back.
     */
    T run(Transaction transaction);
}
