// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.groups;

import io.mnemic.client.ErrorClass;
import org.jspecify.annotations.Nullable;

/**
 * What follows when an attempt of some work ended without its answer: the page's table of what is sent again, whole, and
 * what follows a question about a lost commit.
 */
public final class SentAgain {
    private SentAgain() {}

    /** What was attempted. */
    public enum Work {
        /** A statement that is no declared read, or a batch. */
        STATEMENT,
        /** A declared read. */
        DECLARED_READ,
        /** A transaction function. */
        TRANSACTION,
        /** What runs on a lease, in a transaction begun by hand or on a single connection. */
        PINNED
    }

    /** How the attempt ended. */
    public enum End {
        /** Nothing of the request was written. */
        NOT_WRITTEN,
        /** A SessionEnded or SessionTerminated failed it, so the server never ran it. */
        NOT_RUN,
        /** The server answered with an error. */
        ANSWERED,
        /** The answer was lost after the request was written. */
        LOST
    }

    /** What follows. */
    public enum Next {
        /** The work is sent again after a pause, as the next of the attempts that are counted. */
        AGAIN,
        /** The server changed or went away: the work is sent again as long as there is time for a change. */
        CHANGED,
        /** The work is sent again, and the attempt counts as none. */
        UNCOUNTED,
        /** The work is sent once more, to the server that takes writes, whose answer is final. */
        ON_WRITABLE,
        /** The client asks what became of the transaction. */
        SETTLE,
        /** The work fails with an unknown outcome. */
        UNKNOWN,
        /** The work fails with the error that ended the attempt. */
        FAIL,
        /** The transaction committed: the work's value is returned. */
        RETURN,
        /** The question is asked once more, after a pause. */
        ASK
    }

    /**
     * An attempt that ended.
     *
     * @param end how it ended
     * @param errorClass the class of the error that answered it, or {@code null} for one the client does not know
     * @param inDoubt whether that error says that a commit may have taken effect, or {@code null} when it does not say
     * @param refusedUser whether a server that only reads refused the user of a declared read
     * @param rows whether the application was handed a row
     * @param commitWritten for a transaction, whether its {@code COMMIT} was written
     */
    public record Attempt(
            End end,
            @Nullable ErrorClass errorClass,
            @Nullable Boolean inDoubt,
            boolean refusedUser,
            boolean rows,
            boolean commitWritten) {}

    /** What follows an attempt of the work. */
    public static Next after(Work work, Attempt attempt) {
        return switch (work) {
            case PINNED -> Next.FAIL;
            case STATEMENT -> afterStatement(attempt);
            case DECLARED_READ -> afterRead(attempt);
            case TRANSACTION -> afterTransaction(attempt);
        };
    }

    private static Next afterStatement(Attempt attempt) {
        return switch (attempt.end()) {
            case NOT_WRITTEN -> attempt.rows() ? Next.FAIL : Next.UNCOUNTED;
            case NOT_RUN -> attempt.rows() ? Next.FAIL : Next.CHANGED;
            case LOST -> Next.UNKNOWN;
            case ANSWERED -> {
                if (attempt.inDoubt() == null) {
                    yield Next.FAIL;
                }
                if (attempt.inDoubt()) {
                    yield Next.UNKNOWN;
                }
                yield attempt.errorClass() == ErrorClass.TRANSIENT && !attempt.rows() ? Next.CHANGED : Next.FAIL;
            }
        };
    }

    private static Next afterRead(Attempt attempt) {
        if (attempt.rows()) {
            return Next.FAIL;
        }
        return switch (attempt.end()) {
            case NOT_WRITTEN -> Next.UNCOUNTED;
            case NOT_RUN, LOST -> Next.CHANGED;
            case ANSWERED -> {
                if (attempt.refusedUser()) {
                    yield Next.ON_WRITABLE;
                }
                boolean inDoubt = attempt.inDoubt() != null && attempt.inDoubt();
                yield attempt.errorClass() == ErrorClass.TRANSIENT && !inDoubt ? Next.CHANGED : Next.FAIL;
            }
        };
    }

    private static Next afterTransaction(Attempt attempt) {
        return switch (attempt.end()) {
            case NOT_WRITTEN -> Next.UNCOUNTED;
            case NOT_RUN -> Next.CHANGED;
            case LOST -> attempt.commitWritten() ? Next.SETTLE : Next.CHANGED;
            case ANSWERED -> {
                if (attempt.inDoubt() == null ? attempt.commitWritten() : attempt.inDoubt()) {
                    yield Next.SETTLE;
                }
                yield switch (attempt.errorClass()) {
                    case TRANSIENT -> Next.CHANGED;
                    case CONFLICT, RESOURCE_PRESSURE -> Next.AGAIN;
                    case null, default -> Next.FAIL;
                };
            }
        };
    }

    /** Whether the server of an attempt this error ended does not count as one the call failed on. */
    public static boolean keepsServer(@Nullable ErrorClass errorClass) {
        return errorClass == ErrorClass.CONFLICT || errorClass == ErrorClass.RESOURCE_PRESSURE;
    }

    /** What follows the answer to a question about a transaction, the word the server gave. */
    public static Next settled(String word) {
        return switch (word) {
            case "committed" -> Next.RETURN;
            case "not-committed" -> Next.CHANGED;
            case "running" -> Next.ASK;
            default -> Next.UNKNOWN;
        };
    }

    /** What follows when a question about a transaction was refused with this class, {@code null} for one not known. */
    public static Next settledByRefusal(@Nullable ErrorClass errorClass) {
        return errorClass == ErrorClass.TRANSIENT ? Next.ASK : Next.UNKNOWN;
    }
}
