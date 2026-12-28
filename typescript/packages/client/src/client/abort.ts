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

/** Waits for `milliseconds`, or until `wake` is aborted, and fails with the reason of `signal` when that is. */
export async function pause(milliseconds: number, signal: AbortSignal | undefined, wake?: AbortSignal): Promise<void> {
  signal?.throwIfAborted();
  const { promise, resolve } = Promise.withResolvers<undefined>();
  const end = (): void => {
    resolve(undefined);
  };
  // The pause is part of a call the application waits for, so its timer keeps the process alive until the call goes on.
  const timer = setTimeout(end, milliseconds);
  signal?.addEventListener('abort', end, { once: true });
  wake?.addEventListener('abort', end, { once: true });
  await promise;
  clearTimeout(timer);
  signal?.removeEventListener('abort', end);
  wake?.removeEventListener('abort', end);
  if (signal?.aborted === true) {
    throw abortReason(signal);
  }
}
