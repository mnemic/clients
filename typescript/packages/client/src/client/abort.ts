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
