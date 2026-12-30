// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.protocol.Event;
import java.io.Serial;
import java.util.UUID;
import org.jspecify.annotations.Nullable;

/**
 * Whether a commit took effect cannot be known: running the work again may apply it twice, and dropping it may lose it.
 * {@link #transactionId()} names the transaction that may have committed.
 *
 * <p>It is still the error the server answered, with its class and code, for an error the server marked with the
 * transaction it left in doubt and for a {@code COMMIT} answered {@code COMMIT_OUTCOME_UNKNOWN}. On a connection opened
 * with {@link ConnectionOptions.Builder#reportUnknownCommitOutcomes} it is also the failure of a {@code COMMIT}, or of a
 * statement sent on its own, that was written and never answered to its end: {@code Cancellation / COMMIT_OUTCOME_UNKNOWN},
 * whose cause is the connection's failure. No transaction function runs its work again after one.
 */
public final class TransactionOutcomeUnknownException extends ServerException {
    @Serial
    private static final long serialVersionUID = 1L;

    private final UUID transactionId;

    /**
     * Makes the exception of a commit whose outcome is unknown.
     *
     * @param errorClass the error's class
     * @param code the error's stable code
     * @param serverMessage the message, for people
     * @param sessionState what the session held once the request settled, when an answer said
     * @param transactionId the transaction that may have committed
     * @param cause the connection's failure when no answer came, and {@code null} for an error the server answered
     */
    public TransactionOutcomeUnknownException(
            ErrorClass errorClass,
            String code,
            String serverMessage,
            @Nullable SessionState sessionState,
            UUID transactionId,
            @Nullable Throwable cause) {
        super(errorClass, code, serverMessage, sessionState, cause);
        this.transactionId = transactionId;
    }

    /** The unknown outcome of a commit whose request was written and never answered, since the connection failed. */
    static TransactionOutcomeUnknownException unanswered(UUID transactionId, MnemicException failure) {
        return new TransactionOutcomeUnknownException(
                ErrorClass.CANCELLATION,
                Event.ErrorFrame.COMMIT_OUTCOME_UNKNOWN,
                "The connection ended after the request was written and before its answer arrived, so its transaction may"
                        + " have committed.",
                null,
                transactionId,
                failure);
    }

    /**
     * The failure of the {@code COMMIT} of a transaction, which its {@code BEGIN TRANSACTION} named: one answered
     * {@code COMMIT_OUTCOME_UNKNOWN} names the transaction, and any other is itself.
     */
    static MnemicException ofCommit(MnemicException failure, UUID transactionId) {
        if (failure instanceof ServerException answered
                && !(failure instanceof TransactionOutcomeUnknownException)
                && answered.code().equals(Event.ErrorFrame.COMMIT_OUTCOME_UNKNOWN)) {
            return new TransactionOutcomeUnknownException(
                    answered.errorClass(),
                    answered.code(),
                    answered.serverMessage(),
                    answered.sessionState().orElse(null),
                    transactionId,
                    null);
        }
        return failure;
    }

    /**
     * The failure of a {@code COMMIT} that no server could tell the outcome of: one that names the transaction is itself,
     * and any other is its cause.
     */
    static TransactionOutcomeUnknownException unsettled(MnemicException failure, UUID transactionId) {
        if (failure instanceof TransactionOutcomeUnknownException known) {
            return known;
        }
        if (failure instanceof ServerException answered) {
            return new TransactionOutcomeUnknownException(
                    answered.errorClass(),
                    answered.code(),
                    answered.serverMessage(),
                    answered.sessionState().orElse(null),
                    transactionId,
                    answered);
        }
        return unanswered(transactionId, failure);
    }

    /** The failure of a question about a transaction that no server answered in time. */
    static TransactionOutcomeUnknownException unanswerable(MnemicException failure, UUID transactionId) {
        return new TransactionOutcomeUnknownException(
                ErrorClass.CANCELLATION,
                Event.ErrorFrame.COMMIT_OUTCOME_UNKNOWN,
                "No server said in time what became of the transaction: " + failure.getMessage(),
                null,
                transactionId,
                failure);
    }

    /** The failure of a call that asked what became of a transaction when the pool closed. */
    static TransactionOutcomeUnknownException closed(IllegalStateException closed, UUID transactionId) {
        return new TransactionOutcomeUnknownException(
                ErrorClass.CANCELLATION,
                Event.ErrorFrame.COMMIT_OUTCOME_UNKNOWN,
                "The pool closed before a server said what became of the transaction, which may have committed.",
                null,
                transactionId,
                closed);
    }

    /** The failure of a {@code COMMIT} once a server told that the transaction did not commit. */
    static MnemicException notCommitted(MnemicException failure) {
        if (!(failure instanceof TransactionOutcomeUnknownException unknown)) {
            return failure;
        }
        if (unknown.getCause() instanceof MnemicException lost) {
            return new ConnectionException(
                    "The connection ended before the COMMIT was answered, and the transaction did not commit: "
                            + lost.getMessage(),
                    RequestOutcome.NOT_SENT,
                    lost);
        }
        return new ServerException(
                unknown.errorClass(),
                unknown.code(),
                unknown.serverMessage(),
                unknown.sessionState().orElse(null),
                unknown);
    }

    /**
     * The transaction that may have committed. What the server says of it speaks of that transaction alone: a batch whose
     * statements ended one before it with a {@code COMMIT} saved that one's work also when this one did not commit.
     */
    public UUID transactionId() {
        return transactionId;
    }

    /** Never: running the transaction again could apply its work twice. */
    @Override
    public boolean isRetryable() {
        return false;
    }
}
