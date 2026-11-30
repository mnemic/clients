// SPDX-License-Identifier: Apache-2.0
// Subscriptions over the pushes a connection routes (push.md, subscriptions.md): a SUBSCRIBE statement makes one, its pushes
// arrive through an async iterator in the order the server sent them, and UNSUBSCRIBE, a reset, the connection's end or the
// server ends it.
import type { ChangeNotificationFrame, ChangeType, DocumentKey, PluginNotificationFrame } from '../protocol/server-frames.ts';
import type { SubscriptionKind } from '../protocol/server-frames.ts';
import { DateTime } from '../values/date-time.ts';
import { leadingWord } from './brackets.ts';

/** A committed change to a document a change or dependency subscription watches: the document's key, never its contents. */
export interface ChangeNotification {
  /** `change` for `SUBSCRIBE TO …`, `dependency` for `SUBSCRIBE TO DEPENDENCY …`. */
  readonly kind: 'change' | 'dependency';
  readonly subscriptionId: string;
  /** The changed document's collection, as the catalog names it when the push is made, such as `[Shop].[Orders]`. */
  readonly collection: string;
  /** The document's primary key, with its type. */
  readonly key: DocumentKey;
  readonly changeType: ChangeType;
  /**
   * When the change committed, or for `VersionActivated` and `VersionExpired` the temporal boundary at which the version took
   * effect or ended; in UTC.
   */
  readonly timestamp: DateTime;
  /**
   * For a dependency subscription, the referenced document whose change reached the dependent one `collection` and `key` name;
   * `null` for a change subscription.
   */
  readonly source: { readonly collection: string; readonly key: DocumentKey } | null;
}

/** An event a plugin emitted on the channel a plugin subscription watches. */
export interface PluginNotification {
  readonly kind: 'plugin';
  readonly subscriptionId: string;
  /** The emitting plugin's identity, as `LIST PLUGINS` lists it. */
  readonly pluginId: string;
  readonly channel: string;
  /** The event's bytes, whose meaning belongs to the plugin. */
  readonly payload: Uint8Array;
}

/** A push a subscription receives. */
export type Notification = ChangeNotification | PluginNotification;

/** The options of `subscribe`. */
export interface SubscribeOptions {
  /** Cancels the `SUBSCRIBE`: a subscription the server made all the same is ended with `UNSUBSCRIBE` before the call rejects. */
  readonly signal?: AbortSignal;
  /**
   * How many notifications may wait for the application to read them before the connection stops reading, so the server's own
   * flow control holds back the next ones: 1,024 by default. The connection's other answers wait with them.
   */
  readonly bufferSize?: number;
}

/**
 * Refuses what `subscribe` cannot run, before the statement is sent and before a pool leases a connection for it: a statement
 * whose first word, past the white space MQL skips and comments (`leadingWord`), is not `SUBSCRIBE` in any case, `SUBSCRIBED`,
 * `SUBSCRIBE1` and `UNSUBSCRIBE` among them, one that begins with no word, as one that begins with U+00A0 does, and a buffer size
 * that is not an integer of 1 or more.
 */
export function checkSubscribe(mql: string, options: SubscribeOptions | undefined): void {
  // MQL reads its keywords in any case; the word is ASCII letters, digits and underscores alone.
  if (leadingWord(mql)?.toUpperCase() !== 'SUBSCRIBE') {
    throw new TypeError('subscribe runs a SUBSCRIBE statement; run any other statement with execute.');
  }
  const bufferSize = options?.bufferSize;
  if (bufferSize !== undefined && (!Number.isInteger(bufferSize) || bufferSize < 1)) {
    throw new RangeError('bufferSize must be an integer of 1 or more.');
  }
}

/** @internal The notification a change push makes. */
export function changeNotification(frame: ChangeNotificationFrame, kind: 'change' | 'dependency'): ChangeNotification {
  return {
    kind,
    subscriptionId: frame.subscriptionId,
    collection: frame.collection,
    key: frame.key,
    changeType: frame.changeType,
    timestamp: DateTime.fromTicks(frame.timestamp),
    source:
      frame.sourceCollection === null || frame.sourceKey === null ? null : { collection: frame.sourceCollection, key: frame.sourceKey },
  };
}

/** @internal The notification a plugin push makes. */
export function pluginNotification(frame: PluginNotificationFrame): PluginNotification {
  return { kind: 'plugin', subscriptionId: frame.subscriptionId, pluginId: frame.pluginId, channel: frame.channel, payload: frame.payload };
}

/** @internal What a subscription asks of the connection that routes it. */
export interface SubscriptionHost {
  /** Sends `UNSUBSCRIBE` and, once it is answered, stops routing the identifier. */
  unsubscribe(subscriptionId: string): Promise<void>;
  /** A subscription's backlog fell below, or rose to, its buffer size. */
  backlogChanged(): void;
}

const DEFAULT_BUFFER_SIZE = 1024;

/**
 * One subscription: its pushes, in the order the server sent them, through `for await`. Leaving the loop early, `unsubscribe()`
 * and `await using` end it with `UNSUBSCRIBE`. The iteration ends when the owner ends the subscription: an `unsubscribe()`, a reset
 * of the session, the connection closed or a lease given back. It throws when the server ends it, with the `MnemicError` of a
 * dropped collection (`User / COLLECTION_NOT_FOUND`), or when the connection fails, with that failure, once the notifications
 * that arrived before are read. Nothing is replayed: a subscription made again after a failure misses what changed meanwhile.
 */
export class Subscription implements AsyncIterable<Notification>, AsyncDisposable {
  /** The identifier the server named the subscription by, which `UNSUBSCRIBE` names. */
  readonly id: string;
  /** Which pushes the subscription receives. */
  readonly kind: SubscriptionKind;
  readonly #host: SubscriptionHost;
  readonly #bufferSize: number;
  readonly #buffer: Notification[] = [];
  /** `open` delivers; `stopping` delivers nothing more while its `UNSUBSCRIBE` runs; `ended` is final. */
  #state: 'open' | 'stopping' | 'ended' = 'open';
  #failure: Error | null = null;
  #wake: (() => void) | null = null;
  #unsubscribing: Promise<void> | null = null;
  readonly #ended: Promise<void>;
  readonly #settle: { resolve: () => void; reject: (error: Error) => void };
  readonly #onEnd: (() => void)[] = [];

  /** @internal */
  constructor(id: string, kind: SubscriptionKind, host: SubscriptionHost, bufferSize: number = DEFAULT_BUFFER_SIZE) {
    if (!Number.isInteger(bufferSize) || bufferSize < 1) {
      throw new RangeError('bufferSize must be an integer of 1 or more.');
    }
    this.id = id;
    this.kind = kind;
    this.#host = host;
    this.#bufferSize = bufferSize;
    const { promise, resolve, reject } = Promise.withResolvers<undefined>();
    this.#ended = promise;
    this.#settle = {
      resolve: () => {
        resolve(undefined);
      },
      reject,
    };
    // `ended` is the application's to observe; an end nobody awaits is no unhandled rejection.
    promise.catch(() => undefined);
  }

  /**
   * Settles when the subscription ended: resolves when its owner ended it, rejects with the server's `MnemicError` when the server
   * ended it, or with the connection's failure.
   */
  get ended(): Promise<void> {
    return this.#ended;
  }

  /** Whether the subscription still delivers notifications. */
  get active(): boolean {
    return this.#state === 'open';
  }

  /** @internal Whether notifications wait unread up to the buffer size, which stops the connection reading. */
  get backlogged(): boolean {
    return this.#state === 'open' && this.#buffer.length >= this.#bufferSize;
  }

  /** @internal Runs a callback once the subscription ended, whichever way. */
  onEnded(callback: () => void): void {
    if (this.#state === 'ended') {
      callback();
    } else {
      this.#onEnd.push(callback);
    }
  }

  /** @internal Takes a push the connection routed to the subscription. */
  deliver(notification: Notification): void {
    if (this.#state !== 'open') {
      return;
    }
    this.#buffer.push(notification);
    if (this.#buffer.length === this.#bufferSize) {
      this.#host.backlogChanged();
    }
    this.#notify();
  }

  /** @internal Ends the subscription: quietly when its owner ended it, with the error when the server or the connection did. */
  end(failure: Error | null): void {
    if (this.#state === 'ended') {
      return;
    }
    const stopping = this.#state === 'stopping';
    this.#state = 'ended';
    if (failure === null || stopping) {
      this.#buffer.length = 0;
      this.#settle.resolve();
    } else {
      this.#failure = failure;
      this.#settle.reject(failure);
    }
    this.#host.backlogChanged();
    this.#notify();
    for (const callback of this.#onEnd.splice(0)) {
      callback();
    }
  }

  #notify(): void {
    const wake = this.#wake;
    this.#wake = null;
    wake?.();
  }

  /**
   * Ends the subscription with `UNSUBSCRIBE`: delivery stops at once, notifications not read yet are dropped, and the call settles
   * once the server answered. One that fails can be called again; one of a subscription that already ended sends nothing.
   */
  unsubscribe(): Promise<void> {
    if (this.#state === 'ended') {
      return Promise.resolve();
    }
    this.#unsubscribing ??= this.#unsubscribe().finally(() => {
      this.#unsubscribing = null;
    });
    return this.#unsubscribing;
  }

  async #unsubscribe(): Promise<void> {
    if (this.#state === 'open') {
      this.#state = 'stopping';
      this.#buffer.length = 0;
      this.#host.backlogChanged();
      this.#notify();
    }
    try {
      await this.#host.unsubscribe(this.id);
    } catch (error) {
      // A subscription the server, the session or the connection's end released is over: there is nothing left to release.
      if ((this.#state as string) === 'ended') {
        return;
      }
      throw error;
    }
    this.end(null);
  }

  [Symbol.asyncDispose](): Promise<void> {
    return this.unsubscribe();
  }

  [Symbol.asyncIterator](): AsyncIterator<Notification> {
    return {
      next: () => this.#next(),
      return: async (): Promise<IteratorResult<Notification>> => {
        await this.unsubscribe();
        return { done: true, value: undefined };
      },
    };
  }

  async #next(): Promise<IteratorResult<Notification>> {
    for (;;) {
      const notification = this.#buffer.shift();
      if (notification !== undefined) {
        if (this.#buffer.length === this.#bufferSize - 1) {
          this.#host.backlogChanged();
        }
        return { done: false, value: notification };
      }
      if (this.#failure !== null) {
        const failure = this.#failure;
        this.#failure = null;
        throw failure;
      }
      if (this.#state !== 'open') {
        return { done: true, value: undefined };
      }
      await new Promise<void>((resolve) => {
        this.#wake = resolve;
      });
    }
  }
}
