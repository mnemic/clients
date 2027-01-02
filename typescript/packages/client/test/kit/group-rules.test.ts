// SPDX-License-Identifier: Apache-2.0
// group-rules.json (conformance.md#group-rulesjson): every trace played to the rules for several servers, the whole table of what is
// sent again, and the texts of a position.
import { describe, expect, it } from 'vitest';
import { ERROR_CLASSES, type ErrorClass } from '../../src/errors.ts';
import { parsePosition, positionText } from '../../src/groups/position.ts';
import {
  afterAsking,
  saysNothingOfTheServer,
  whatFollows,
  type AfterAsking,
  type Asked,
  type Ending,
  type Next,
  type Work,
} from '../../src/groups/sent-again.ts';
import { GROUP_TIMERS, type GroupTimers } from '../../src/groups/timers.ts';
import { groupId, TracePlayer, type Trace } from '../support/group-traces.ts';
import { readKit } from '../support/kit.ts';

interface PositionVector {
  readonly text: string;
  readonly valid?: false;
  readonly group: number;
  readonly value: string;
  readonly database: string;
}

/** A row of the table: a member it leaves out stands for every value. */
interface SentAgainRow {
  readonly work: readonly Work[];
  readonly end?: readonly Ending['end'][];
  readonly class?: readonly (ErrorClass | 'unknown')[];
  readonly outcome?: readonly (0 | 1 | null)[];
  readonly refusedUser?: boolean;
  readonly rows?: boolean;
  readonly commitWritten?: boolean;
  readonly next: Next;
}

interface SettledRow {
  readonly answer?: string;
  readonly lost?: true;
  readonly refused?: readonly (ErrorClass | 'unknown')[];
  readonly notAnswered?: true;
  readonly next: AfterAsking;
}

const kit = readKit('group-rules.json') as {
  timers: Omit<GroupTimers, 'nextCheckMs'>;
  timersWithoutWatches: Pick<GroupTimers, 'nextCheckMs'>;
  positions: PositionVector[];
  traces: Trace[];
  sentAgain: SentAgainRow[];
  keepsServer: string[];
  settled: SettledRow[];
};

const CLASSES = [...ERROR_CLASSES, 'unknown'] as const;
const BOTH = [false, true];

/** Every combination of work and end, with the row of the table it is in. */
function* combinations(): Generator<{ work: Work; ending: Ending; rows: boolean; refusedUser: boolean; commitWritten: boolean }> {
  for (const work of ['statement', 'declaredRead', 'transaction', 'pinned'] as const) {
    for (const rows of BOTH) {
      for (const refusedUser of BOTH) {
        for (const commitWritten of BOTH) {
          for (const end of ['notWritten', 'notRun', 'lost'] as const) {
            yield { work, ending: { end }, rows, refusedUser, commitWritten };
          }
          for (const errorClass of CLASSES) {
            for (const outcome of [0, 1, null] as const) {
              yield { work, ending: { end: 'answered', errorClass, outcome }, rows, refusedUser, commitWritten };
            }
          }
        }
      }
    }
  }
}

function isIn(
  row: SentAgainRow,
  { work, ending, rows, refusedUser, commitWritten }: ReturnType<typeof combinations> extends Generator<infer T> ? T : never,
): boolean {
  const answered = ending.end === 'answered' ? ending : null;
  return (
    row.work.includes(work) &&
    (row.end?.includes(ending.end) ?? true) &&
    (row.class === undefined || (answered !== null && row.class.includes(answered.errorClass))) &&
    (row.outcome === undefined || (answered !== null && row.outcome.includes(answered.outcome))) &&
    (row.refusedUser ?? refusedUser) === refusedUser &&
    (row.rows ?? rows) === rows &&
    (row.commitWritten ?? commitWritten) === commitWritten
  );
}

describe('group-rules.json', () => {
  it('holds the times the client works by', () => {
    expect(GROUP_TIMERS).toEqual({ ...kit.timers, ...kit.timersWithoutWatches });
  });

  it('holds traces with watches and without', () => {
    expect(new Set(kit.traces.map((trace) => trace.options?.watches ?? true))).toEqual(new Set([true, false]));
  });

  it.each(kit.traces)('plays: $name', (trace) => {
    new TracePlayer(trace, { ...kit.timers, ...kit.timersWithoutWatches }).play();
  });

  it('is followed for every combination of work and end', () => {
    for (const combination of combinations()) {
      const rows = kit.sentAgain.filter((row) => isIn(row, combination));
      const where = JSON.stringify(combination);
      expect(rows, where).toHaveLength(1);
      expect(whatFollows(combination), where).toBe(rows[0]?.next);
    }
  });

  it('is followed for the server of the attempt that ended', () => {
    expect(CLASSES.filter((errorClass) => saysNothingOfTheServer({ end: 'answered', errorClass, outcome: 0 }))).toEqual(kit.keepsServer);
    expect(saysNothingOfTheServer({ end: 'lost' })).toBe(false);
  });

  it.each(kit.settled)('is followed once the client asked what became of a transaction: %o', (row) => {
    const answers: Asked[] =
      row.answer !== undefined
        ? [{ answer: row.answer }]
        : row.refused !== undefined
          ? row.refused.map((errorClass) => ({ refused: errorClass }))
          : [row.lost === true ? 'lost' : 'notAnswered'];
    expect(answers.map(afterAsking)).toEqual(answers.map(() => row.next));
  });

  it.each(kit.positions)('reads the position $text', (vector) => {
    const position = parsePosition(vector.text);
    if (vector.valid === false) {
      expect(position).toBeNull();
      return;
    }
    expect(position).toEqual({ group: groupId(vector.group), value: BigInt(vector.value), database: vector.database });
    expect(position === null ? null : positionText(position)).toBe(vector.text);
  });
});
