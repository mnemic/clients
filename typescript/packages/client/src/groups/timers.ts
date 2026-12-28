// SPDX-License-Identifier: Apache-2.0
/** The times and bounds a client works with several servers by (server-groups.md#timers), in milliseconds but for the attempts. */
export interface GroupTimers {
  /** Between two Pings of a watch, and of a connection that awaits an answer. */
  readonly heartbeatMs: number;
  /** For the Pong. */
  readonly pongMs: number;
  /** For a sign of life of a server that another took over from. */
  readonly shortPongMs: number;
  /** For a check until its `Connect` is written, and then for the answer. */
  readonly checkMs: number;
  readonly signInMs: number;
  /** From the start of one check of a server to the start of the next, at least. */
  readonly checkGapMs: number;
  /** From the start of a check that has not ended to that of the next, for a client without background work. */
  readonly nextCheckMs: number;
  /** After a failure of a server that is `Down`, doubling up to the most. */
  readonly downFirstMs: number;
  readonly downMostMs: number;
  readonly refusedMs: number;
  /** For a call to find a server and open a connection there. */
  readonly selectMs: number;
  /** For finding out what became of a transaction whose `COMMIT` was lost. */
  readonly settleMs: number;
  /** How much slower than the fastest a server may be that still gets reads. */
  readonly latencyWindowMs: number;
  /** The least age a read with a staleness lets a server have. */
  readonly staleFloorMs: number;
  /** The ceiling of the pause before the second attempt, doubling up to the most. */
  readonly pauseFirstMs: number;
  readonly pauseMostMs: number;
  readonly attempts: number;
}

export const GROUP_TIMERS: GroupTimers = {
  heartbeatMs: 10_000,
  pongMs: 5_000,
  shortPongMs: 2_000,
  checkMs: 5_000,
  signInMs: 30_000,
  checkGapMs: 500,
  nextCheckMs: 1_000,
  downFirstMs: 500,
  downMostMs: 10_000,
  refusedMs: 10_000,
  selectMs: 15_000,
  settleMs: 30_000,
  latencyWindowMs: 15,
  staleFloorMs: 2_000,
  pauseFirstMs: 20,
  pauseMostMs: 1_000,
  attempts: 5,
};
