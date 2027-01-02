// SPDX-License-Identifier: Apache-2.0
// The state of one connection, without I/O: requests become the bytes to write, the bytes read become events. It owns no socket,
// timer or clock; a transport feeds it what it reads, writes what it hands out and runs the timers.
import {
  answersCancellation,
  MnemicConnectionError,
  MnemicError,
  MnemicProtocolError,
  MnemicSessionEndedError,
  type RequestOutcome,
} from '../errors.ts';
import type { Row } from '../values/value.ts';
import { malformed } from './bytes.ts';
import {
  buildCancelRequest,
  buildConnect,
  buildExecuteMql,
  buildPing,
  buildResetSession,
  type ClientFrame,
  type ExecuteMqlFields,
} from './client-frames.ts';
import { askWithoutRefused, Feature, type ConnectAsk } from './connect.ts';
import {
  MAX_FRAME_LENGTH,
  MAX_FRAME_LENGTH_BEFORE_CONNECT,
  MAX_PENDING_REQUEST_BYTES,
  MAX_PENDING_REQUESTS,
  MAX_REQUEST_ID,
  Opcode,
} from './constants.ts';
import { isBlank } from './fold.ts';
import { FrameDecoder, type Frame } from './framer.ts';
import { compileRowPlan, decodeRow, type RowPlan } from './rows.ts';
import type { ResultSchema } from './schema.ts';
import {
  correlatedRequestId,
  parseChangeNotification,
  parseConnectOk,
  parseError,
  parseMqlOk,
  parsePluginNotification,
  parsePong,
  parseResetOk,
  parseResultEnd,
  parseResultSchemaFrame,
  parseSchemaChanged,
  parseSessionEnded,
  parseSessionTerminated,
  parseStatementAnnotations,
  parseSubscriptionEnded,
  type ChangeNotificationFrame,
  type ConnectOkFrame,
  type ErrorFrame,
  type MqlOkFrame,
  type PluginNotificationFrame,
  type ResetOkFrame,
  type ResultEndFrame,
  type SessionEndedFrame,
  type SessionTerminatedFrame,
  type StatementAnnotationsFrame,
  type SubscriptionEndedFrame,
  type SubscriptionKind,
} from './server-frames.ts';

import { parseServerGroup, type ServerReport } from './server-group.ts';

export type { SubscriptionKind } from './server-frames.ts';

/** The kinds of request, which share one identifier space. */
export type RequestKind = 'connect' | 'reset' | 'execute';

/**
 * Where the connection is: `unauthenticated` until a `Connect` succeeds, `ready` after, and once it can serve nothing more
 * `terminated` (the server ended the session), `faulted` (a protocol violation), `ended` (the server's stream ended) or
 * `closed` (the client abandoned it).
 */
export type ConnectionPhase = 'unauthenticated' | 'ready' | 'terminated' | 'faulted' | 'ended' | 'closed';

/** What the connection reports, in the order it read the frames. */
export type ProtocolEvent =
  | { readonly type: 'connected'; readonly requestId: number; readonly frame: ConnectOkFrame }
  /**
   * The server refused the Connect `requestId` for something it does not know, so the connection sent it again without that, as the
   * request `repeatedAs`, whose answer is the Connect's.
   */
  | { readonly type: 'connectRepeated'; readonly requestId: number; readonly repeatedAs: number }
  | { readonly type: 'reset'; readonly requestId: number; readonly frame: ResetOkFrame }
  | { readonly type: 'resultSchema'; readonly requestId: number; readonly schema: ResultSchema }
  | { readonly type: 'row'; readonly requestId: number; readonly row: Row; readonly size: number }
  /**
   * `cancelled` is set when the request was cancelled and the cancellation table reports the answer as cancellation: rows that
   * are no statement's outcome. Rows a statement that ran to completion returned are its result, a cancel or not.
   */
  | { readonly type: 'resultEnd'; readonly requestId: number; readonly frame: ResultEndFrame; readonly cancelled: boolean }
  /** An MqlOk is the statement's result, a cancel or not: a write that completed is never reported cancelled. */
  | { readonly type: 'mqlOk'; readonly requestId: number; readonly frame: MqlOkFrame }
  /** The values server plugins set on the statement's answer, right before the event that ends it. */
  | { readonly type: 'statementAnnotations'; readonly requestId: number; readonly frame: StatementAnnotationsFrame }
  /** `cancelled` is set when the request was cancelled and the error answers that cancellation (conventions.md#cancellation). */
  | { readonly type: 'error'; readonly requestId: number; readonly frame: ErrorFrame; readonly cancelled: boolean }
  /** A request that will get no answer: the connection failed, or the client withdrew it before writing it. */
  | { readonly type: 'requestFailed'; readonly requestId: number; readonly error: Error; readonly outcome: RequestOutcome }
  | { readonly type: 'pong'; readonly echo: Uint8Array }
  | { readonly type: 'changeNotification'; readonly frame: ChangeNotificationFrame }
  | { readonly type: 'pluginNotification'; readonly frame: PluginNotificationFrame }
  | { readonly type: 'subscriptionEnded'; readonly frame: SubscriptionEndedFrame; readonly error: MnemicError }
  | { readonly type: 'schemaChanged'; readonly schemaLevel: number }
  /** The server's report of its group, newer than the one read before it on this connection, a Connect-Ok's included. */
  | { readonly type: 'serverGroup'; readonly report: ServerReport }
  | { readonly type: 'sessionTerminated'; readonly frame: SessionTerminatedFrame; readonly error: MnemicError }
  | { readonly type: 'sessionEnded'; readonly frame: SessionEndedFrame; readonly error: MnemicSessionEndedError }
  | { readonly type: 'fault'; readonly error: MnemicProtocolError }
  /** The server's stream ended at a frame boundary. */
  | { readonly type: 'end' }
  /** The client ended its side of the connection on its own, as after a refused ResetSession; it sends nothing more on it. */
  | { readonly type: 'closes'; readonly error: MnemicConnectionError };

interface Request {
  readonly id: number;
  readonly kind: RequestKind;
  readonly frame: ClientFrame;
  /** The body's bytes, opcode excluded, which count toward the pending budget. */
  readonly size: number;
  /** What a Connect carries, kept until its answer, since it may go again without something its server does not know. */
  readonly connect: ConnectRequest | null;
  /** Whether the request asked for a total count, without which a ResultEnd carries none. */
  readonly totalCount: boolean;
  /** Whether the request asked for its commit's outcome, which decides the layout of an Error answering it. */
  readonly commitOutcome: boolean;
  /** Set once the answer's StatementAnnotations was read, behind which only its terminal frame comes. */
  annotated: boolean;
  written: boolean;
  cancelSent: boolean;
  plan: RowPlan | null;
}

/** What a `Connect` carries. */
export interface ConnectRequest extends ConnectAsk {
  readonly dbName: string;
  readonly user: string;
  readonly password: string;
}

/** Refuses a `Connect` as `connect` refuses it on a new connection, so a client refuses it before it opens a socket. */
export function checkConnect(connect: ConnectRequest): void {
  checkLength('connect', buildConnect({ ...connect, requestId: 1 }), MAX_FRAME_LENGTH_BEFORE_CONNECT);
}

function checkLength(kind: RequestKind, frame: ClientFrame, limit: number): void {
  const length = frame.bytes.length - 4;
  if (length > limit) {
    throw new RangeError(`The ${kind} frame is ${length} bytes long; ${limit} is the limit in force.`);
  }
}

/** Limits of the pending-request window, which a test may narrow. */
export interface ProtocolConnectionOptions {
  readonly maxPendingRequests?: number;
  readonly maxPendingRequestBytes?: number;
  /** The first request identifier to use; identifiers count up from it. */
  readonly firstRequestId?: number;
}

/**
 * One connection's protocol state: the handshake, request identifiers that are nonzero and never reused, the pending-request
 * window, each request's answer grammar, the session-state byte, the heartbeat, push routing by subscription identifier,
 * session termination and faults that fail every pending request.
 *
 * Calls that submit work return at once; `takeOutgoing()` hands out the bytes to write and `pollEvents()` what was read.
 */
export class ProtocolConnection {
  readonly #framer = new FrameDecoder();
  readonly #maxRequests: number;
  readonly #maxBytes: number;
  #nextId: number;
  #phase: ConnectionPhase = 'unauthenticated';
  #authenticated = false;
  #bound = false;
  /** The database name the current binding's Connect named, which a rebinding Connect must name byte for byte to keep its floor. */
  #boundName: string | null = null;
  #schemaLevel = 0;
  #serverVersion: string | null = null;
  #features = 0;
  #report: ServerReport | null = null;
  #sessionState = 0;
  #holdsState = false;
  #reusable = true;
  #windowBytes = 0;
  readonly #inFlight = new Map<number, Request>();
  readonly #queue: Request[] = [];
  readonly #pings: Uint8Array[] = [];
  readonly #routes = new Map<string, SubscriptionKind>();
  #outgoing: Uint8Array[] = [];
  #events: ProtocolEvent[] = [];

  constructor(options?: ProtocolConnectionOptions) {
    this.#maxRequests = options?.maxPendingRequests ?? MAX_PENDING_REQUESTS;
    this.#maxBytes = options?.maxPendingRequestBytes ?? MAX_PENDING_REQUEST_BYTES;
    this.#nextId = options?.firstRequestId ?? 1;
  }

  get phase(): ConnectionPhase {
    return this.#phase;
  }

  /** Whether a `Connect` has succeeded on this connection, which raises the frame size limit. */
  get authenticated(): boolean {
    return this.#authenticated;
  }

  /** The schema level of the bound database, as Connect-Ok, Reset-Ok and SchemaChanged last reported it. */
  get schemaLevel(): number {
    return this.#schemaLevel;
  }

  /** The server's release, from the last Connect-Ok. */
  get serverVersion(): string | null {
    return this.#serverVersion;
  }

  /** The features the last successful Connect asked for: none once a server refused them and it went again without them. */
  get features(): number {
    return this.#features;
  }

  /** The newest report the server gave of its group in this session, `null` when it told of none. */
  get serverReport(): ServerReport | null {
    return this.#report;
  }

  /** The session-state byte of the last terminal answer, 0 after a successful Connect or ResetSession. */
  get sessionState(): number {
    return this.#sessionState;
  }

  /** Whether any answer since the last successful Connect or ResetSession reported state; a pool resets such a session first. */
  get holdsSessionState(): boolean {
    return this.#holdsState;
  }

  /** Whether the connection may still be handed to another user: false once a reset failed or the connection stopped. */
  get reusable(): boolean {
    return this.#reusable && (this.#phase === 'ready' || this.#phase === 'unauthenticated');
  }

  /** Requests written and awaiting their terminal answers. */
  get inFlight(): number {
    return this.#inFlight.size;
  }

  /** Requests waiting for room in the pending window, not yet written. */
  get queued(): number {
    return this.#queue.length;
  }

  /** Body bytes of the requests in flight. */
  get windowBytes(): number {
    return this.#windowBytes;
  }

  /** Pings written whose Pong has not arrived. */
  get pingsOutstanding(): number {
    return this.#pings.length;
  }

  /** The kinds of the subscriptions routed, by identifier. */
  get subscriptions(): ReadonlyMap<string, SubscriptionKind> {
    return this.#routes;
  }

  /** The bytes to write, in order, since the last call. */
  takeOutgoing(): Uint8Array[] {
    const out = this.#outgoing;
    this.#outgoing = [];
    return out;
  }

  /** What was read since the last call, in order. */
  pollEvents(): ProtocolEvent[] {
    const events = this.#events;
    this.#events = [];
    return events;
  }

  #checkOpen(): void {
    if (this.#phase !== 'unauthenticated' && this.#phase !== 'ready') {
      throw new MnemicConnectionError(`The connection is ${this.#phase} and takes no further request.`, 'closed', { outcome: 'not-sent' });
    }
  }

  /** The next request identifier, which a request takes only once its frame is built. */
  #peekId(): number {
    if (this.#nextId > MAX_REQUEST_ID) {
      this.#reusable = false;
      throw new MnemicConnectionError('The connection has used every request identifier; open a new one.', 'request-ids-exhausted', {
        outcome: 'not-sent',
      });
    }
    return this.#nextId;
  }

  #frameLimit(): number {
    return this.#authenticated ? MAX_FRAME_LENGTH : MAX_FRAME_LENGTH_BEFORE_CONNECT;
  }

  #submit(
    kind: RequestKind,
    build: (id: number) => ClientFrame,
    asked: { readonly connect?: ConnectRequest; readonly totalCount?: boolean; readonly commitOutcome?: boolean } = {},
  ): number {
    this.#checkOpen();
    // The identifier is spent only once the frame is built, so a value without an encoding costs none.
    const id = this.#peekId();
    const frame = build(id);
    checkLength(kind, frame, this.#frameLimit());
    this.#nextId = id + 1;
    this.#queue.push(newRequest(id, kind, frame, asked));
    this.#admit();
    return id;
  }

  /**
   * Sends a `Connect`, the first request of a connection, or a rebinding one later; returns its request identifier. One that asks for
   * or gives something its server does not know goes again without it, as the event `connectRepeated` says.
   */
  connect(connect: ConnectRequest): number {
    return this.#submit('connect', (requestId) => buildConnect({ ...connect, requestId }), { connect });
  }

  /** Queues, ahead of every waiting request, the Connect that goes in place of one the server refused, and says whether one does. */
  #repeatConnect(request: Request, refusal: ErrorFrame): boolean {
    const without = request.connect === null ? null : askWithoutRefused(request.connect, refusal.errorClass, refusal.code);
    if (request.connect === null || without === null || this.#nextId > MAX_REQUEST_ID) {
      return false;
    }
    const { dbName, user, password } = request.connect;
    const connect: ConnectRequest = { dbName, user, password, ...without };
    const id = this.#nextId++;
    this.#queue.unshift(newRequest(id, 'connect', buildConnect({ ...connect, requestId: id }), { connect }));
    this.#events.push({ type: 'connectRepeated', requestId: request.id, repeatedAs: id });
    return true;
  }

  /** Sends a `ResetSession`; returns its request identifier. */
  reset(): number {
    return this.#submit('reset', (requestId) => buildResetSession(requestId));
  }

  /** Sends an `ExecuteMql`; returns its request identifier. Only a connection whose `Connect` succeeded runs statements. */
  execute(fields: Omit<ExecuteMqlFields, 'requestId'>): number {
    if (this.#phase === 'unauthenticated') {
      throw new MnemicConnectionError('No Connect has succeeded on the connection, so it runs no statement.', 'closed', {
        outcome: 'not-sent',
      });
    }
    return this.#submit('execute', (requestId) => buildExecuteMql({ ...fields, requestId }), {
      totalCount: fields.includeTotalCount === true,
      commitOutcome: fields.reportCommitOutcome === true,
    });
  }

  /**
   * Cancels a statement. One not yet written is withdrawn and never sent, failing with an `AbortError` of the client's own, since
   * no server answered it; one written gets a `CancelRequest`, and its own terminal answer settles it. A `Connect` or
   * `ResetSession` cannot be cancelled.
   */
  cancel(requestId: number): void {
    const queuedAt = this.#queue.findIndex((r) => r.id === requestId);
    if (queuedAt >= 0) {
      const request = this.#queue[queuedAt];
      if (request?.kind !== 'execute') {
        throw new TypeError(`Request ${requestId} is a ${request?.kind ?? 'request'}, which cannot be cancelled.`);
      }
      this.#queue.splice(queuedAt, 1);
      this.#events.push({
        type: 'requestFailed',
        requestId,
        outcome: 'not-sent',
        error: new DOMException('The statement was cancelled before it was sent.', 'AbortError'),
      });
      this.#admit();
      return;
    }
    const request = this.#inFlight.get(requestId);
    if (request === undefined || request.cancelSent || this.#phase !== 'ready') {
      return;
    }
    if (request.kind !== 'execute') {
      throw new TypeError(`Request ${requestId} is a ${request.kind}, which cannot be cancelled.`);
    }
    request.cancelSent = true;
    this.#outgoing.push(buildCancelRequest(requestId).bytes);
  }

  /** Sends a `Ping` with an opaque payload; its Pong echoes the first 64 bytes. */
  ping(payload: Uint8Array): void {
    this.#checkOpen();
    const frame = buildPing(payload);
    if (frame.bytes.length - 4 > this.#frameLimit()) {
      throw new RangeError(`The Ping is ${frame.bytes.length - 4} bytes long; ${this.#frameLimit()} is the limit in force.`);
    }
    this.#pings.push(payload.slice(0, 64));
    this.#outgoing.push(frame.bytes);
  }

  /** Stops subscription routing for an identifier, such as one `UNSUBSCRIBE` ended; later pushes for it are ignored. */
  releaseSubscription(subscriptionId: string): void {
    this.#routes.delete(subscriptionId);
  }

  /** Writes the queued requests the window has room for, in order. */
  #admit(): void {
    while (this.#queue.length > 0) {
      const next = this.#queue[0];
      if (next === undefined) {
        break;
      }
      // Until a Connect succeeds the server handles one request at a time and reads nothing while it does.
      const maxRequests = this.#authenticated ? this.#maxRequests : 1;
      const empty = this.#inFlight.size === 0;
      if (!empty && (this.#inFlight.size >= maxRequests || this.#windowBytes + next.size > this.#maxBytes)) {
        break;
      }
      this.#queue.shift();
      next.written = true;
      this.#inFlight.set(next.id, next);
      this.#windowBytes += next.size;
      this.#outgoing.push(next.frame.bytes);
    }
  }

  /** Takes bytes read from the server. */
  receive(chunk: Uint8Array): void {
    if (this.#phase === 'faulted' || this.#phase === 'ended' || this.#phase === 'closed') {
      return;
    }
    try {
      for (const frame of this.#framer.push(chunk)) {
        this.#handle(frame);
        if (this.#isStopped()) {
          break;
        }
      }
    } catch (error) {
      if (!(error instanceof MnemicProtocolError)) {
        throw error;
      }
      this.#fault(error);
    }
  }

  #isStopped(): boolean {
    return this.#phase === 'faulted' || this.#phase === 'ended' || this.#phase === 'closed';
  }

  /** The end of the server's stream. */
  receiveEnd(): void {
    if (this.#isStopped()) {
      return;
    }
    try {
      this.#framer.end();
    } catch (error) {
      if (error instanceof MnemicProtocolError) {
        this.#fault(error);
        return;
      }
      throw error;
    }
    const terminated = this.#phase === 'terminated';
    this.#phase = 'ended';
    this.#reusable = false;
    // After the notice that ended the session the client reads nothing more: the end of the stream behind it reports nothing.
    if (terminated) {
      return;
    }
    this.#failAll(
      (outcome) => new MnemicConnectionError('The server closed the connection before the answer arrived.', 'closed', { outcome }),
    );
    this.#routes.clear();
    this.#events.push({ type: 'end' });
  }

  /** The client abandons the connection: every request still awaiting its answer fails, and the connection takes no more. */
  abandon(reason: Error = new MnemicConnectionError('The connection was closed.', 'closed')): void {
    if (this.#isStopped()) {
      return;
    }
    this.#phase = 'closed';
    this.#reusable = false;
    const kind = reason instanceof MnemicConnectionError ? reason.reason : 'closed';
    this.#failAll((outcome) => new MnemicConnectionError(reason.message, kind, { outcome, cause: reason }));
    this.#routes.clear();
  }

  /** Ends the connection from the client's side on its own, failing what awaits an answer, and reports it. */
  #closeOnItsOwn(error: MnemicConnectionError): void {
    this.#phase = 'closed';
    this.#reusable = false;
    this.#failAll((outcome) => new MnemicConnectionError(error.message, error.reason, { outcome, cause: error }));
    this.#routes.clear();
    this.#events.push({ type: 'closes', error });
  }

  #failAll(error: (outcome: RequestOutcome) => Error): void {
    const written = [...this.#inFlight.values()];
    const unsent = this.#queue.splice(0);
    this.#inFlight.clear();
    this.#windowBytes = 0;
    this.#pings.length = 0;
    for (const request of written) {
      this.#events.push({ type: 'requestFailed', requestId: request.id, outcome: 'unknown', error: error('unknown') });
    }
    for (const request of unsent) {
      this.#events.push({ type: 'requestFailed', requestId: request.id, outcome: 'not-sent', error: error('not-sent') });
    }
  }

  #fault(error: MnemicProtocolError): void {
    this.#phase = 'faulted';
    this.#reusable = false;
    this.#failAll((outcome) => new MnemicProtocolError(error.message, { cause: error, outcome }));
    this.#routes.clear();
    this.#events.push({ type: 'fault', error });
  }

  #handle(frame: Frame): void {
    if (this.#phase === 'terminated') {
      malformed(`A frame of opcode 0x${frame.opcode.toString(16)} followed the notice that ended the session.`, 'grammar');
    }
    switch (frame.opcode) {
      case Opcode.Ok:
      case Opcode.Error:
      case Opcode.ResultSchema:
      case Opcode.Row:
      case Opcode.ResultEnd:
      case Opcode.MqlOk:
      case Opcode.StatementAnnotations:
        this.#handleAnswer(frame);
        return;
      case Opcode.Pong:
        this.#handlePong(frame.payload);
        return;
      case Opcode.ChangeNotification:
        this.#handleChange(parseChangeNotification(frame.payload));
        return;
      case Opcode.PluginNotification:
        this.#handlePlugin(parsePluginNotification(frame.payload));
        return;
      case Opcode.SubscriptionEnded:
        this.#handleSubscriptionEnded(parseSubscriptionEnded(frame.payload));
        return;
      case Opcode.SchemaChanged:
        this.#handleSchemaChanged(parseSchemaChanged(frame.payload).schemaLevel);
        return;
      case Opcode.ServerGroup:
        this.#handleServerGroup(frame.payload);
        return;
      case Opcode.SessionTerminated:
        this.#handleTerminated(parseSessionTerminated(frame.payload));
        return;
      case Opcode.SessionEnded:
        this.#handleSessionEnded(parseSessionEnded(frame.payload));
        return;
      default:
        malformed(`The opcode 0x${frame.opcode.toString(16)} is no frame a server sends.`, 'opcode');
    }
  }

  #settle(request: Request, sessionState: number | null): void {
    this.#inFlight.delete(request.id);
    this.#windowBytes -= request.size;
    if (sessionState !== null) {
      this.#sessionState = sessionState;
      if (sessionState !== 0) {
        this.#holdsState = true;
      }
    }
    this.#admit();
  }

  /** Whether the session's Connect, the last that succeeded, asked for a feature. */
  #asked(feature: number): boolean {
    return this.#authenticated && (this.#features & feature) !== 0;
  }

  #handleAnswer(frame: Frame): void {
    const name = OPCODE_NAMES[frame.opcode] ?? 'frame';
    if (frame.opcode === Opcode.StatementAnnotations && !this.#asked(Feature.StatementAnnotations)) {
      malformed('A StatementAnnotations arrived on a session that did not ask for it.');
    }
    const id = correlatedRequestId(frame.payload, name);
    const request = this.#inFlight.get(id);
    if (request === undefined) {
      malformed(`A ${name} names request ${id}, which awaits no answer.`, 'correlation');
    }
    const error = frame.opcode === Opcode.Error ? parseError(frame.payload, request.commitOutcome) : null;
    // Answers arrive in the order their requests were sent; only a refusal over the pending budget may overtake.
    const head = this.#inFlight.values().next().value;
    if (head !== request && (error?.errorClass !== 'ResourcePressure' || error.code !== 'REQUEST_QUEUE_FULL')) {
      malformed(`A ${name} answers request ${id} while request ${head?.id ?? 0}, sent before it, awaits its answer.`, 'order');
    }
    if (error !== null) {
      if (request.kind === 'reset') {
        this.#reusable = false;
      }
      const repeated = request.kind === 'connect' && this.#repeatConnect(request, error);
      this.#settle(request, error.sessionState);
      if (repeated) {
        return;
      }
      this.#events.push({
        type: 'error',
        requestId: id,
        frame: error,
        cancelled: request.cancelSent && answersCancellation(error),
      });
      if (request.kind === 'reset') {
        // A session that could not be reset is no one's to reuse: the connection closes at once and sends nothing more.
        this.#closeOnItsOwn(new MnemicConnectionError('The session could not be reset, so the connection was closed.', 'session-unusable'));
      }
      return;
    }
    if (request.kind === 'connect' || request.kind === 'reset') {
      if (frame.opcode !== Opcode.Ok) {
        malformed(`A ${name} answers the ${request.kind} request ${id}, which takes only Ok or Error.`, 'grammar');
      }
      if (request.kind === 'connect') {
        this.#onConnectOk(request, parseConnectOk(frame.payload, ((request.connect?.features ?? 0) & Feature.ServerGroup) !== 0));
      } else {
        this.#onResetOk(request, parseResetOk(frame.payload));
      }
      return;
    }
    this.#handleExecuteAnswer(request, frame, name);
  }

  #onConnectOk(request: Request, ok: ConnectOkFrame): void {
    // A Connect naming, byte for byte, the database the connection is bound to binds it again, at no lower level; any other
    // binding starts its levels anew.
    const dbName = request.connect?.dbName ?? '';
    const rebindsSame = this.#bound && dbName === this.#boundName;
    if (rebindsSame && ok.schemaLevel < this.#schemaLevel) {
      malformed(`The Connect-Ok reported the schema level ${ok.schemaLevel}, below ${this.#schemaLevel} of the same database.`);
    }
    this.#authenticated = true;
    this.#phase = 'ready';
    this.#bound = !isBlank(dbName);
    this.#boundName = this.#bound ? dbName : null;
    this.#features = request.connect?.features ?? 0;
    this.#schemaLevel = ok.schemaLevel;
    this.#serverVersion = ok.serverVersion;
    // The reports of a new session are those of the server that serves it, compared with none of the session before.
    this.#report = ok.serverGroup;
    // A rebinding Connect replaces the whole session: no push of the old session's subscriptions follows its Connect-Ok.
    this.#routes.clear();
    this.#holdsState = false;
    this.#settle(request, 0);
    this.#events.push({ type: 'connected', requestId: request.id, frame: ok });
  }

  #onResetOk(request: Request, ok: ResetOkFrame): void {
    if (this.#bound && ok.schemaLevel < this.#schemaLevel) {
      malformed(`The Reset-Ok reported the schema level ${ok.schemaLevel}, below ${this.#schemaLevel} read before it.`);
    }
    this.#schemaLevel = ok.schemaLevel;
    this.#routes.clear();
    this.#holdsState = false;
    this.#settle(request, 0);
    this.#events.push({ type: 'reset', requestId: request.id, frame: ok });
  }

  #handleExecuteAnswer(request: Request, frame: Frame, name: string): void {
    const id = request.id;
    const streaming = request.plan !== null;
    if (request.annotated && frame.opcode !== Opcode.ResultEnd && frame.opcode !== Opcode.MqlOk) {
      malformed(`A ${name} answers request ${id} after its StatementAnnotations, behind which only the answer's end comes.`, 'grammar');
    }
    switch (frame.opcode) {
      case Opcode.StatementAnnotations: {
        const annotations = parseStatementAnnotations(frame.payload);
        request.annotated = true;
        this.#events.push({ type: 'statementAnnotations', requestId: id, frame: annotations });
        return;
      }
      case Opcode.ResultSchema: {
        if (streaming) {
          malformed(`A second ResultSchema answers request ${id}.`, 'grammar');
        }
        const { schema } = parseResultSchemaFrame(frame.payload);
        request.plan = compileRowPlan(schema);
        this.#events.push({ type: 'resultSchema', requestId: id, schema });
        return;
      }
      case Opcode.Row: {
        if (request.plan === null) {
          malformed(`A Row answers request ${id} before its ResultSchema.`, 'grammar');
        }
        const row = decodeRow(request.plan, frame.payload, 4);
        this.#events.push({ type: 'row', requestId: id, row, size: frame.payload.length - 4 });
        return;
      }
      case Opcode.ResultEnd: {
        if (!streaming) {
          malformed(`A ResultEnd answers request ${id} before its ResultSchema.`, 'grammar');
        }
        const end = parseResultEnd(frame.payload);
        if (!request.totalCount && end.totalCount !== -1n) {
          malformed(`The ResultEnd of request ${id} carries the total count ${end.totalCount}, which the request did not ask for.`);
        }
        this.#settle(request, end.sessionState);
        this.#events.push({ type: 'resultEnd', requestId: id, frame: end, cancelled: request.cancelSent && !end.statementOutcome });
        return;
      }
      case Opcode.MqlOk: {
        if (streaming) {
          malformed(`An MqlOk answers request ${id} after its ResultSchema.`, 'grammar');
        }
        const ok = parseMqlOk(frame.payload);
        if (ok.subscriptionId !== null && ok.subscriptionKind !== null) {
          if (this.#routes.has(ok.subscriptionId)) {
            malformed(`SUBSCRIBE named the subscription '${ok.subscriptionId}', which the session already holds.`);
          }
          // Routing starts, with the subscription's kind, before the next frame is read: the first push can follow at once.
          this.#routes.set(ok.subscriptionId, ok.subscriptionKind);
        }
        this.#settle(request, ok.sessionState);
        this.#events.push({ type: 'mqlOk', requestId: id, frame: ok });
        return;
      }
      default:
        malformed(`A ${name} answers the statement ${id}, which takes no Ok.`, 'grammar');
    }
  }

  #handlePong(payload: Uint8Array): void {
    const { echo } = parsePong(payload);
    const expected = this.#pings.shift();
    if (expected === undefined) {
      malformed('A Pong arrived for no Ping.', 'correlation');
    }
    if (expected.length !== echo.length || expected.some((b, i) => b !== echo[i])) {
      malformed('A Pong echoes bytes other than the oldest Ping awaiting one carried.', 'correlation');
    }
    this.#events.push({ type: 'pong', echo });
  }

  /** Whether a push reaches a routed subscription; a push its subscription's kind does not allow is malformed. */
  #route(subscriptionId: string, kind: SubscriptionKind): boolean {
    const known = this.#routes.get(subscriptionId);
    if (known === undefined) {
      return false;
    }
    if (known !== kind) {
      malformed(`A ${kind} push reached the ${known} subscription '${subscriptionId}'.`);
    }
    return true;
  }

  #handleChange(frame: ChangeNotificationFrame): void {
    if (this.#route(frame.subscriptionId, frame.sourceKey === null ? 'change' : 'dependency')) {
      this.#events.push({ type: 'changeNotification', frame });
    }
  }

  #handlePlugin(frame: PluginNotificationFrame): void {
    if (this.#route(frame.subscriptionId, 'plugin')) {
      this.#events.push({ type: 'pluginNotification', frame });
    }
  }

  #handleSubscriptionEnded(frame: SubscriptionEndedFrame): void {
    if (!this.#routes.has(frame.subscriptionId)) {
      return;
    }
    if (this.#routes.get(frame.subscriptionId) === 'plugin') {
      malformed(`SubscriptionEnded ended the plugin subscription '${frame.subscriptionId}'.`);
    }
    this.#routes.delete(frame.subscriptionId);
    const error = new MnemicError(frame.message, frame.errorClass, frame.code, null);
    this.#events.push({ type: 'subscriptionEnded', frame, error });
  }

  #handleSchemaChanged(level: number): void {
    if (!this.#authenticated || !this.#bound) {
      malformed('A SchemaChanged arrived on a connection bound to no database.');
    }
    // On one binding the levels only rise: above the Connect-Ok's, every Reset-Ok's and every SchemaChanged's before.
    if (level <= this.#schemaLevel) {
      malformed(`SchemaChanged reported the schema level ${level}, not above ${this.#schemaLevel}.`);
    }
    this.#schemaLevel = level;
    this.#events.push({ type: 'schemaChanged', schemaLevel: level });
  }

  #handleServerGroup(payload: Uint8Array): void {
    if (!this.#asked(Feature.ServerGroup)) {
      malformed('A ServerGroup arrived on a session that did not ask for it.');
    }
    const report = parseServerGroup(payload);
    if (this.#report?.instance === report.instance && report.number <= this.#report.number) {
      return;
    }
    this.#report = report;
    this.#events.push({ type: 'serverGroup', report });
  }

  #handleTerminated(frame: SessionTerminatedFrame): void {
    const error = new MnemicError(frame.message, frame.errorClass, frame.code, null);
    this.#endSession(error);
    this.#events.push({ type: 'sessionTerminated', frame, error });
  }

  #handleSessionEnded(frame: SessionEndedFrame): void {
    if (!this.#asked(Feature.SessionEnded)) {
      malformed('A SessionEnded arrived on a session that did not ask for it.');
    }
    const error = new MnemicSessionEndedError(frame.message, frame.reason);
    this.#endSession(error);
    this.#events.push({ type: 'sessionEnded', frame, error });
  }

  /** The notice of a session the server ended: every request awaiting its answer fails with it, and no frame follows it. */
  #endSession(error: MnemicError): void {
    this.#phase = 'terminated';
    this.#reusable = false;
    this.#failAll(() => error);
    this.#routes.clear();
  }
}

function newRequest(
  id: number,
  kind: RequestKind,
  frame: ClientFrame,
  asked: { readonly connect?: ConnectRequest; readonly totalCount?: boolean; readonly commitOutcome?: boolean },
): Request {
  return {
    id,
    kind,
    frame,
    size: frame.bytes.length - 5,
    connect: asked.connect ?? null,
    totalCount: asked.totalCount === true,
    commitOutcome: asked.commitOutcome === true,
    annotated: false,
    written: false,
    cancelSent: false,
    plan: null,
  };
}

const OPCODE_NAMES: Readonly<Record<number, string>> = {
  [Opcode.Ok]: 'Ok',
  [Opcode.Error]: 'Error',
  [Opcode.ResultSchema]: 'ResultSchema',
  [Opcode.Row]: 'Row',
  [Opcode.ResultEnd]: 'ResultEnd',
  [Opcode.MqlOk]: 'MqlOk',
  [Opcode.StatementAnnotations]: 'StatementAnnotations',
};
