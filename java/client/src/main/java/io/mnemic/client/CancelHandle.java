// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.locks.ReentrantLock;

/**
 * Cancels the requests it is given to, from any thread. A request given a cancelled handle is cancelled at once.
 *
 * <p>Each cancelled request is settled by its own answer: a statement that completed first is reported with its result,
 * so a write that committed is never reported as cancelled, and one that did not fails with a
 * {@link CancelledException}. A request not written to the connection yet is withdrawn and never reaches the server.
 */
public final class CancelHandle {
    private final ReentrantLock lock = new ReentrantLock();
    private final List<Runnable> targets = new ArrayList<>();
    private boolean cancelled;

    /** A handle that cancelled nothing yet. */
    public CancelHandle() {}

    /** Cancels every request the handle was given to and still awaits its answer, and every request given it later. */
    public void cancel() {
        List<Runnable> cancelling;
        lock.lock();
        try {
            if (cancelled) {
                return;
            }
            cancelled = true;
            cancelling = new ArrayList<>(targets);
            targets.clear();
        } finally {
            lock.unlock();
        }
        for (Runnable target : cancelling) {
            target.run();
        }
    }

    /** Whether {@link #cancel()} was called. */
    public boolean isCancelled() {
        lock.lock();
        try {
            return cancelled;
        } finally {
            lock.unlock();
        }
    }

    /** Runs {@code target} when the handle is cancelled, at once when it already is; running the result detaches it. */
    Runnable attach(Runnable target) {
        lock.lock();
        try {
            if (!cancelled) {
                targets.add(target);
                return () -> detach(target);
            }
        } finally {
            lock.unlock();
        }
        target.run();
        return () -> {};
    }

    private void detach(Runnable target) {
        lock.lock();
        try {
            targets.remove(target);
        } finally {
            lock.unlock();
        }
    }
}
