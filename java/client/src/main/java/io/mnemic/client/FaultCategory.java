// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

/** The rule a malformed server frame broke, in the conformance kit's terms. */
public enum FaultCategory {
    /** A length below 1 or above 16 777 216, or a stream that ended inside a frame. */
    FRAMING,
    /** An opcode no server sends, a client's own opcode included. */
    OPCODE,
    /** A request identifier no request awaits the answer of, or a Pong no Ping awaits or with another echo. */
    CORRELATION,
    /** An answer to a request sent behind one that still awaits its terminal frame. */
    ORDER,
    /** A frame out of place in its request's answer, such as a Row before the ResultSchema. */
    GRAMMAR,
    /** A body that breaks its layout or its rules. */
    BODY
}
