// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

/** What is known of a request that failed without its answer. */
public enum RequestOutcome {
    /** The request never reached the server, so it did nothing; sending it again is safe. */
    NOT_SENT,
    /** The request was written and its answer never came: it may have run, and a write it carried may have committed. */
    UNKNOWN
}
