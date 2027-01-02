// SPDX-License-Identifier: Apache-2.0
// Every frame of frames.json: each client frame built from its fields gives its bytes, each server frame parses to its fields,
// and every malformed payload is refused, by its parser and on a connection.
import { describe, expect, it } from 'vitest';
import { MnemicProtocolError } from '../../src/index.ts';
import {
  buildCancelRequest,
  buildConnect,
  buildExecuteMql,
  buildPing,
  buildResetSession,
  framePayload,
  type ClientFrame,
} from '../../src/protocol/client-frames.ts';
import { ExecuteFlag, Opcode } from '../../src/protocol/constants.ts';
import { FrameDecoder } from '../../src/protocol/framer.ts';
import { serverFrameFields } from '../support/frames.ts';
import { ANSWERS_OUTCOME, askedFor, fromHex, parameterFromCanonical, readKit, toHex } from '../support/kit.ts';
import { connectedSession } from '../support/harness.ts';
import { connectFieldsOf } from '../support/sessions.ts';

interface FrameVector {
  readonly name: string;
  readonly requires?: readonly string[];
  readonly answers?: string;
  readonly direction: 'client' | 'server';
  readonly opcode: number;
  readonly payload: string;
  readonly frame: string;
  readonly fields: Record<string, unknown>;
}

interface MalformedVector {
  readonly name: string;
  readonly requires?: readonly string[];
  readonly answers?: string;
  readonly opcode: number;
  readonly payload: string;
}

const file = readKit('frames.json') as { frames: FrameVector[]; malformed: MalformedVector[] };
const kit = { frames: file.frames.filter(askedFor), malformed: file.malformed.filter(askedFor) };

function buildClientFrame(vector: FrameVector): ClientFrame {
  const f = vector.fields;
  switch (vector.opcode) {
    case Opcode.Connect:
    case Opcode.ConnectWithSessionParameters:
      expect(f['protocolVersion']).toBe(1);
      return buildConnect({ requestId: f['requestId'] as number, ...connectFieldsOf(f) });
    case Opcode.ResetSession:
      return buildResetSession(f['requestId'] as number);
    case Opcode.CancelRequest:
      return buildCancelRequest(f['targetRequestId'] as number);
    case Opcode.Ping:
      return buildPing(fromHex(f['payload'] as string));
    case Opcode.ExecuteMql: {
      const parameters = (f['parameters'] as { name: string; type: string; value: unknown }[]).map(
        (p) => [p.name, parameterFromCanonical(p.type, p.value)] as const,
      );
      const page = f['pageOffset'] === undefined ? undefined : { offset: f['pageOffset'] as number, limit: f['pageLimit'] as number };
      const built = buildExecuteMql({
        requestId: f['requestId'] as number,
        mql: f['mql'] as string,
        parameters,
        includeTotalCount: f['includeTotalCount'] as boolean,
        readSources: f['readSources'] as boolean,
        reportCommitOutcome: ((f['flags'] as number) & ExecuteFlag.CommitOutcome) !== 0,
        ...(typeof f['txId'] === 'string' ? { txId: f['txId'] } : {}),
        ...(f['maxStalenessMs'] === undefined
          ? {}
          : { read: { maxStalenessMs: f['maxStalenessMs'] as number, minPosition: BigInt(f['minPosition'] as string) } }),
        ...(page === undefined ? {} : { page }),
      });
      expect(framePayload(built)[4]).toBe(f['flags']);
      return built;
    }
    default:
      throw new Error(`No builder for the client opcode ${vector.opcode}.`);
  }
}

/** A server frame parsed and laid out as the kit lays out its fields. */
function parseServerFrame(vector: FrameVector | MalformedVector): Record<string, unknown> {
  return serverFrameFields(vector.opcode, fromHex(vector.payload), vector.answers);
}

describe('frames.json frames', () => {
  const clientFrames = kit.frames.filter((f) => f.direction === 'client');
  const serverFrames = kit.frames.filter((f) => f.direction === 'server');

  it('holds client and server frames', () => {
    expect(clientFrames.length).toBeGreaterThan(0);
    expect(serverFrames.length).toBeGreaterThan(0);
  });

  it.each(clientFrames)('builds $name', (vector) => {
    const built = buildClientFrame(vector);
    expect(built.opcode).toBe(vector.opcode);
    expect(toHex(framePayload(built))).toBe(vector.payload);
    expect(toHex(built.bytes)).toBe(vector.frame);
  });

  it.each(serverFrames)('parses $name', (vector) => {
    const [frame, ...rest] = new FrameDecoder().push(fromHex(vector.frame));
    expect(rest).toHaveLength(0);
    expect(frame?.opcode).toBe(vector.opcode);
    expect(toHex(frame!.payload)).toBe(vector.payload);
    expect(parseServerFrame(vector)).toEqual(vector.fields);
  });
});

describe('frames.json malformed payloads', () => {
  it('holds malformed payloads', () => {
    expect(kit.malformed.length).toBeGreaterThan(0);
  });

  it.each(kit.malformed)('refuses $name', (vector) => {
    expect(() => parseServerFrame(vector)).toThrow(MnemicProtocolError);
  });

  it.each(kit.malformed)('faults a connection on $name', (vector) => {
    const payload = fromHex(vector.payload);
    const correlated = [Opcode.MqlOk, Opcode.ResultEnd, Opcode.Error, Opcode.StatementAnnotations].includes(vector.opcode as never);
    const requestId = correlated ? new DataView(payload.buffer).getUint32(0, true) : 2;
    const session = connectedSession({ firstRequestId: requestId - 1 });
    // A push faults the connection whether or not a subscription is routed for it.
    const pending = session.connection.execute({
      mql: 'FROM [Kit].[Scalars]',
      reportCommitOutcome: vector.answers === ANSWERS_OUTCOME,
    });
    if (correlated) {
      expect(pending).toBe(requestId);
      if (vector.opcode === Opcode.ResultEnd) {
        session.serverSends(Opcode.ResultSchema, concat(payload.subarray(0, 4), fromHex('ff01010000000000010001020002004964')));
      }
    }
    session.clear();
    session.serverSends(vector.opcode, payload);
    const events = session.events();
    expect(events.find((e) => e.type === 'fault')).toBeDefined();
    expect(events).toContainEqual(expect.objectContaining({ type: 'requestFailed', requestId: pending, outcome: 'unknown' }));
    expect(session.connection.phase).toBe('faulted');
  });
});

function concat(...parts: Uint8Array[]): Uint8Array {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const part of parts) {
    out.set(part, at);
    at += part.length;
  }
  return out;
}
