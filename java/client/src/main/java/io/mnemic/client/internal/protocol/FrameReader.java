// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import io.mnemic.client.FaultCategory;
import java.util.Arrays;
import org.jspecify.annotations.Nullable;

/**
 * Cuts frames from the bytes of a stream in order. A read can hold part of a frame or several; the reader buffers until
 * it has the four length bytes, checks the length at once, and hands out a frame only once its body is complete.
 */
public final class FrameReader {
    /** The largest length a server frame has: the opcode and the body together. */
    public static final int MAX_LENGTH = 16_777_216;

    private byte[] buffer = new byte[8192];
    private int start;
    private int end;

    /**
     * A frame: its opcode and its body.
     *
     * @param opcode the opcode
     * @param body the body after the opcode
     */
    @SuppressWarnings("ArrayRecordComponent") // Handed to the core once, never compared.
    public record Frame(int opcode, byte[] body) {}

    /** Adds bytes read from the stream. */
    public void feed(byte[] data, int offset, int length) {
        if (length == 0) {
            return;
        }
        if (buffer.length - end < length) {
            int held = end - start;
            if (held + length <= buffer.length && start > 0) {
                System.arraycopy(buffer, start, buffer, 0, held);
            } else {
                byte[] grown = new byte[Math.max(held + length, buffer.length * 2)];
                System.arraycopy(buffer, start, grown, 0, held);
                buffer = grown;
            }
            start = 0;
            end = held;
        }
        System.arraycopy(data, offset, buffer, end, length);
        end += length;
    }

    /**
     * The next complete frame, or {@code null} until one is.
     *
     * @throws Malformed for a length below 1 or above {@link #MAX_LENGTH}, as soon as its four bytes arrive
     */
    public @Nullable Frame next() {
        int held = end - start;
        if (held < 4) {
            return null;
        }
        int length = Bytes.i32(buffer, start);
        if (length < 1 || length > MAX_LENGTH) {
            throw Malformed.of(
                    FaultCategory.FRAMING,
                    "A frame's length is " + Integer.toUnsignedString(length) + ", outside 1 to 16,777,216.");
        }
        if (held - 4 < length) {
            return null;
        }
        int opcode = buffer[start + 4] & 0xFF;
        byte[] body = Arrays.copyOfRange(buffer, start + 5, start + 4 + length);
        start += 4 + length;
        if (start == end) {
            start = 0;
            end = 0;
            if (buffer.length > 1 << 16) {
                buffer = new byte[8192];
            }
        }
        return new Frame(opcode, body);
    }

    /**
     * The stream ended.
     *
     * @throws Malformed when it ended inside a frame
     */
    public void endOfStream() {
        if (end != start) {
            throw Malformed.of(FaultCategory.FRAMING, "The stream ended inside a frame.");
        }
    }

    /** Whether bytes of an incomplete frame are held. */
    public boolean holdsPartialFrame() {
        return end != start;
    }
}
