// SPDX-License-Identifier: Apache-2.0
// A scripted engine behind FakeServer: it answers each ExecuteMql by its text, keeps the session state of a transaction, and
// records what it was asked, so tests can follow the frames a transaction, a batch or a cancel writes.
import { scanTokens } from '../../src/client/brackets.ts';
import type { ErrorClass } from '../../src/errors.ts';
import type { DeclaredRead } from '../../src/protocol/client-frames.ts';
import { Opcode } from '../../src/protocol/constants.ts';
import type { Frame } from '../../src/protocol/framer.ts';
import { guidFromBytes } from '../../src/protocol/guid.ts';
import { decodeStrictUtf8 } from '../../src/protocol/utf8.ts';
import { FakeServer, requestIdOf } from './fake-server.ts';
import {
  connectOk,
  errorBody,
  ID_SCHEMA,
  idRow,
  mqlOk,
  OUTCOME_SCHEMA,
  outcomeRow,
  positionAnnotations,
  resetOk,
  resultEnd,
  resultSchema,
  row,
  sessionEnded,
  sessionTerminated,
} from './server-frames.ts';

/** What the engine does with one statement: answer it, fail it, or leave it unanswered until a test answers it. */
export type Answer =
  /** `txId` is the transaction a `BEGIN TRANSACTION` begins in place of `TX_ID`. */
  | { readonly kind: 'ok'; readonly affected?: bigint; readonly position?: bigint; readonly txId?: string }
  | { readonly kind: 'rows'; readonly ids: readonly number[]; readonly statementOutcome?: boolean; readonly position?: bigint }
  /** With `outcome`, the error says that nothing, or that the engine's transaction, may have taken effect. */
  | { readonly kind: 'error'; readonly errorClass: ErrorClass; readonly code: string; readonly outcome?: 0 | 1; readonly position?: bigint }
  /** What became of a transaction. */
  | { readonly kind: 'outcome'; readonly state: string; readonly position?: bigint; readonly reason?: string }
  | { readonly kind: 'hold' }
  /** The server is gone, with a `position` after it told that one. */
  | { readonly kind: 'close'; readonly position?: bigint }
  /** The server ends the session: SessionTerminated, then the end of the stream. */
  | { readonly kind: 'terminate' }
  /** A server plugin ends the session: SessionEnded, then the end of the stream. */
  | { readonly kind: 'end' };

/** How the client marked a statement: its flags, the transaction it names and what its declared read asks. */
export interface Marks {
  readonly flags: number;
  readonly txId: string | null;
  readonly read: DeclaredRead | null;
}

export interface Received extends Marks {
  readonly requestId: number;
  readonly mql: string;
}

export const TX_ID = '0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13';

/** The flags of an ExecuteMql payload, the transaction it names and what its declared read asks, or null, and where its text begins. */
export function flagsOf(payload: Uint8Array): Marks & { readonly mqlAt: number } {
  const flags = payload[4] ?? 0;
  let at = (flags & 0x04) !== 0 ? 13 : 5;
  const txId = (flags & 0x10) !== 0 ? guidFromBytes(payload.subarray(at, at + 16)) : null;
  at += txId === null ? 0 : 16;
  const view = new DataView(payload.buffer, payload.byteOffset + at);
  const read = (flags & 0x20) !== 0 ? { maxStalenessMs: view.getUint32(0, true), minPosition: view.getBigInt64(4, true) } : null;
  return { flags, txId, read, mqlAt: at + (read === null ? 0 : 12) };
}

/** The statement text of an ExecuteMql payload. */
export function mqlOf(payload: Uint8Array): string {
  const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
  const { mqlAt: at } = flagsOf(payload);
  const length = view.getInt32(at, true);
  return decodeStrictUtf8(payload.subarray(at + 4, at + 4 + length), 'mql');
}

export class FakeEngine {
  readonly server: FakeServer;
  /** Every ExecuteMql, in the order it arrived. */
  readonly statements: Received[] = [];
  /** Request identifiers the client cancelled. */
  readonly cancelled: number[] = [];
  resets = 0;
  inTransaction = false;
  /** Settings or subscriptions the session holds beside a transaction, as session-state bits. */
  extraState = 0;
  /** Answers by statement text; a statement with none is answered `ok`. */
  script: (mql: string, index: number) => Answer | undefined = () => undefined;
  /** What follows a cancel; by default the statement stays unanswered. */
  onCancel: (requestId: number) => void = () => undefined;
  /** Statements left unanswered, by request identifier. */
  readonly held = new Map<number, string>();
  /** The subscriptions the session holds, by identifier: `SUBSCRIBE` adds one, `UNSUBSCRIBE` removes the last one, a reset all. */
  readonly subscriptions = new Set<string>();
  #nextSubscription = 1;
  /** Whether the server ended the stream: what still arrives, as statements sent behind the one it ended at, finds nobody. */
  #gone = false;

  constructor(server: FakeServer = new FakeServer()) {
    this.server = server;
    server.onFrame = (frame, s) => {
      this.#onFrame(frame, s);
    };
  }

  get state(): number {
    return (this.inTransaction ? 0x01 : 0) | this.extraState;
  }

  #onFrame(frame: Frame, server: FakeServer): void {
    if (this.#gone) {
      return;
    }
    switch (frame.opcode) {
      case Opcode.Connect:
      case Opcode.ConnectWithSessionParameters:
        server.send(Opcode.Ok, connectOk(requestIdOf(frame.payload), 1, '1.0.0-test'));
        return;
      case Opcode.Ping:
        server.send(Opcode.Pong, frame.payload.slice(0, 64));
        return;
      case Opcode.ResetSession:
        this.resets++;
        this.inTransaction = false;
        this.extraState = 0;
        this.subscriptions.clear();
        server.send(Opcode.Ok, resetOk(requestIdOf(frame.payload), 1));
        return;
      case Opcode.CancelRequest:
        this.cancelled.push(requestIdOf(frame.payload));
        this.onCancel(requestIdOf(frame.payload));
        return;
      case Opcode.ExecuteMql: {
        const requestId = requestIdOf(frame.payload);
        const mql = mqlOf(frame.payload);
        const index = this.statements.length;
        const { flags, txId, read } = flagsOf(frame.payload);
        this.statements.push({ requestId, mql, flags, txId, read });
        const answer = this.script(mql, index) ?? this.#default(mql);
        this.answer(requestId, mql, answer);
        return;
      }
      default:
        return;
    }
  }

  #default(mql: string): Answer {
    return mql.startsWith('FROM') ? { kind: 'rows', ids: [1] } : { kind: 'ok' };
  }

  /** The bits of the session state the subscriptions add. */
  #subscriptionState(): number {
    return this.subscriptions.size > 0 ? 0x10 : 0;
  }

  #end(): void {
    this.#gone = true;
    this.server.end();
  }

  /** Answers a statement, a held one included. */
  answer(requestId: number, mql: string, answer: Answer): void {
    const server = this.server;
    switch (answer.kind) {
      case 'hold':
        this.held.set(requestId, mql);
        return;
      case 'close':
        this.#tellPosition(requestId, answer.position);
        this.#end();
        return;
      case 'terminate':
        server.send(Opcode.SessionTerminated, sessionTerminated('The session was terminated: the server is stopping.'));
        this.#end();
        return;
      case 'end':
        server.send(Opcode.SessionEnded, sessionEnded());
        this.#end();
        return;
      case 'error':
        // A refused COMMIT ends the transaction; a failed statement inside one leaves it held, abort-only, until ROLLBACK.
        if (mql === 'COMMIT') {
          this.inTransaction = false;
        }
        this.#tellPosition(requestId, answer.position);
        server.send(
          Opcode.Error,
          errorBody(
            requestId,
            this.state,
            `${answer.code} for '${mql}'.`,
            answer.errorClass,
            answer.code,
            answer.outcome === undefined || !this.#asked(requestId) ? undefined : answer.outcome === 1 && TX_ID,
          ),
        );
        return;
      case 'rows':
        server.send(Opcode.ResultSchema, resultSchema(requestId, ID_SCHEMA));
        for (const id of answer.ids) {
          server.send(Opcode.Row, row(requestId, idRow(id)));
        }
        this.#tellPosition(requestId, answer.position);
        server.send(Opcode.ResultEnd, resultEnd(requestId, this.state, answer.statementOutcome ?? false));
        return;
      case 'outcome':
        server.send(Opcode.ResultSchema, resultSchema(requestId, OUTCOME_SCHEMA));
        server.send(Opcode.Row, row(requestId, outcomeRow(answer.state, answer.position ?? null, answer.reason ?? null)));
        server.send(Opcode.ResultEnd, resultEnd(requestId, this.state));
        return;
      case 'ok': {
        this.#tellPosition(requestId, answer.position);
        // Keywords in any case, after blanks and comments, as the client's one scanner reads them.
        const first = scanTokens(mql).find((token) => token.kind !== 'line-comment' && token.kind !== 'block-comment');
        const words = first === undefined ? '' : mql.slice(first.start).toUpperCase();
        if (words.startsWith('SUBSCRIBE')) {
          const id = `sub_${String(this.#nextSubscription++).padStart(16, '0')}`;
          this.subscriptions.add(id);
          const kind = words.startsWith('SUBSCRIBE TO DEPENDENCY')
            ? 'dependency'
            : words.startsWith('SUBSCRIBE TO PLUGIN')
              ? 'plugin'
              : 'change';
          server.send(
            Opcode.MqlOk,
            mqlOk(requestId, { sessionState: this.state | this.#subscriptionState(), subscriptionId: id, subscriptionKind: kind }),
          );
          return;
        }
        if (words.startsWith('UNSUBSCRIBE')) {
          const id = [...this.subscriptions].at(-1);
          if (id !== undefined) {
            this.subscriptions.delete(id);
          }
          server.send(Opcode.MqlOk, mqlOk(requestId, { sessionState: this.state | this.#subscriptionState() }));
          return;
        }
        if (mql.startsWith('BEGIN TRANSACTION')) {
          this.inTransaction = true;
          server.send(
            Opcode.MqlOk,
            mqlOk(requestId, { sessionState: this.state, txId: answer.txId ?? TX_ID, message: 'Transaction started.' }),
          );
          return;
        }
        if (mql === 'COMMIT' || mql === 'ROLLBACK') {
          this.inTransaction = false;
        }
        const affected = answer.affected ?? (mql.startsWith('INSERT') || mql.startsWith('UPDATE') ? 1n : null);
        server.send(Opcode.MqlOk, mqlOk(requestId, { sessionState: this.state, affectedCount: affected }));
        return;
      }
    }
  }

  /** Whether the request asked for its commit's outcome. */
  #asked(requestId: number): boolean {
    return ((this.statements.find((statement) => statement.requestId === requestId)?.flags ?? 0) & 0x08) !== 0;
  }

  #tellPosition(requestId: number, position: bigint | undefined): void {
    if (position !== undefined) {
      this.server.send(Opcode.StatementAnnotations, positionAnnotations(requestId, position));
    }
  }

  /** Answers a held statement now. */
  release(requestId: number, answer: Answer): void {
    const mql = this.held.get(requestId);
    if (mql === undefined) {
      throw new Error(`Request ${requestId} is not held.`);
    }
    this.held.delete(requestId);
    this.answer(requestId, mql, answer);
  }

  /** The statement texts received, in order. */
  get texts(): string[] {
    return this.statements.map((s) => s.mql);
  }
}
