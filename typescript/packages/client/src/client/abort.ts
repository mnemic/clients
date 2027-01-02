// SPDX-License-Identifier: Apache-2.0

/** The reason an aborted signal names, as an `Error`: its own reason when that is one, otherwise an `AbortError`. */
export function abortReason(signal: AbortSignal): Error {
  const reason: unknown = signal.reason;
  return reason instanceof Error ? reason : new DOMException('The operation was aborted.', 'AbortError');
}

/** Whether a failure is the cancellation a signal asked for: its reason, or the `AbortError` that stands for one that is no error. */
export function isAbortOf(error: unknown, signal: AbortSignal | undefined): boolean {
  return signal?.aborted === true && (error === signal.reason || (error instanceof Error && error.name === 'AbortError'));
}

/** Waits for `milliseconds`, and fails with the reason of the caller's `signal`, or of `closed`, the client's end, when either is aborted. */
export async function pause(milliseconds: number, signal: AbortSignal | undefined, closed?: AbortSignal): Promise<void> {
  signal?.throwIfAborted();
  closed?.throwIfAborted();
  const { promise, resolve } = Promise.withResolvers<undefined>();
  const end = (): void => {
    resolve(undefined);
  };
  // The pause is part of a call the application waits for, so its timer keeps the process alive until the call goes on.
  const timer = setTimeout(end, milliseconds);
  signal?.addEventListener('abort', end, { once: true });
  closed?.addEventListener('abort', end, { once: true });
  await promise;
  clearTimeout(timer);
  signal?.removeEventListener('abort', end);
  closed?.removeEventListener('abort', end);
  if (signal?.aborted === true) {
    throw abortReason(signal);
  }
  if (closed?.aborted === true) {
    throw abortReason(closed);
  }
}
