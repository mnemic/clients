// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

/**
 * A pool's connections and waiting acquires at one moment.
 *
 * @param idle the connections the pool holds ready to lease
 * @param used the connections leased, or being probed for a lease or reset on its return; a connection being opened
 *     counts in neither state until it is open
 * @param pending the acquires waiting for a connection
 * @param maxSize the most connections the pool holds
 */
public record PoolStatistics(int idle, int used, int pending, int maxSize) {}
