// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.groups;

/** What failed on a connection to a server. */
public enum Failure {
    /** The connection could not be opened. */
    OPENING,
    /** No Pong came in time. */
    PING,
    /** The connection ended in use, or the server ended the session. */
    ENDED,
    /** A watch ended while nothing was asked of it. */
    WATCH_ENDED,
    /** The server refused the user. */
    CREDENTIALS,
    /** The client does not trust the server's certificate. */
    CERTIFICATE,
    /**
     * The server refused the Connect for another reason, such as a database it does not have yet, which says nothing about
     * the server.
     */
    REFUSED_CONNECT,
    /**
     * The server refused the Connect for now, with an error of the class {@code Transient} or {@code ResourcePressure}, as
     * when its places are taken, which says nothing about the server either.
     */
    REFUSED_FOR_NOW
}
