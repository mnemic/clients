// SPDX-License-Identifier: Apache-2.0
// Fuzzing every decoder: whatever bytes arrive, a decoder returns or throws the client's protocol error, never anything else,
// and never hangs. Random bytes reach the shallow checks; mutations of the kit's own payloads reach the deep ones.
import fc from 'fast-check';
import { describe, expect, it } from 'vitest';
import { MnemicProtocolError } from '../../src/index.ts';
import { ByteReader } from '../../src/protocol/bytes.ts';
import { Opcode } from '../../src/protocol/constants.ts';
import { ProtocolConnection } from '../../src/protocol/connection.ts';
import { FrameDecoder } from '../../src/protocol/framer.ts';
import { readTaggedValue } from '../../src/protocol/parameters.ts';
import { compileRowPlan, decodeRow, type RowPlan } from '../../src/protocol/rows.ts';
import { decodeResultSchema } from '../../src/protocol/schema.ts';
import {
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
} from '../../src/protocol/server-frames.ts';
import { fromHex, readKit } from '../support/kit.ts';
import { connectOk, frame } from '../support/server-frames.ts';

const RUNS = 3000;

/** Runs a decoder and accepts only success or the client's protocol error. */
function survives(decode: () => unknown): boolean {
  try {
    decode();
    return true;
  } catch (error) {
    if (error instanceof MnemicProtocolError) {
      return true;
    }
    throw error;
  }
}

const frames = readKit('frames.json') as {
  frames: { direction: string; opcode: number; payload: string }[];
  malformed: { opcode: number; payload: string }[];
};
const results = readKit('results.json') as { cases: { schema: string; rows: string[] }[] };

const PARSERS: Readonly<Record<number, (payload: Uint8Array) => unknown>> = {
  [Opcode.Ok]: (p) => (p.length === 8 ? parseResetOk(p) : parseConnectOk(p)),
  [Opcode.Error]: (p) => parseError(p, (p[0] ?? 0) % 2 === 1),
  [Opcode.ResultEnd]: parseResultEnd,
  [Opcode.MqlOk]: parseMqlOk,
  [Opcode.ResultSchema]: parseResultSchemaFrame,
  [Opcode.Pong]: parsePong,
  [Opcode.ChangeNotification]: parseChangeNotification,
  [Opcode.SchemaChanged]: parseSchemaChanged,
  [Opcode.PluginNotification]: parsePluginNotification,
  [Opcode.SessionTerminated]: parseSessionTerminated,
  [Opcode.SubscriptionEnded]: parseSubscriptionEnded,
  [Opcode.SessionEnded]: parseSessionEnded,
  [Opcode.StatementAnnotations]: parseStatementAnnotations,
};

const serverSeeds = [...frames.frames.filter((f) => f.direction === 'server'), ...frames.malformed].map((f) => ({
  opcode: f.opcode,
  payload: fromHex(f.payload),
}));

const schemaSeeds = results.cases.map((c) => fromHex(c.schema));
const plans: { plan: RowPlan; rows: Uint8Array[] }[] = results.cases.map((c) => ({
  plan: compileRowPlan(decodeResultSchema(fromHex(c.schema))),
  rows: c.rows.map(fromHex),
}));

/** A mutation of a seed: bytes flipped, set, inserted, deleted, or the whole cut short or extended. */
function mutated(seeds: readonly Uint8Array[]): fc.Arbitrary<Uint8Array> {
  return fc
    .record({
      seed: fc.integer({ min: 0, max: seeds.length - 1 }),
      edits: fc.array(
        fc.record({
          kind: fc.constantFrom('flip', 'set', 'insert', 'delete', 'truncate', 'extend'),
          at: fc.nat(),
          value: fc.integer({ min: 0, max: 255 }),
        }),
        { minLength: 1, maxLength: 4 },
      ),
    })
    .map(({ seed, edits }) => {
      let bytes = [...(seeds[seed] ?? new Uint8Array())];
      for (const edit of edits) {
        const at = bytes.length === 0 ? 0 : edit.at % (bytes.length + 1);
        switch (edit.kind) {
          case 'flip':
            if (at < bytes.length) {
              bytes[at] = (bytes[at] ?? 0) ^ (1 << (edit.value % 8));
            }
            break;
          case 'set':
            if (at < bytes.length) {
              bytes[at] = edit.value;
            }
            break;
          case 'insert':
            bytes.splice(at, 0, edit.value);
            break;
          case 'delete':
            bytes.splice(at, 1);
            break;
          case 'truncate':
            bytes = bytes.slice(0, at);
            break;
          case 'extend':
            bytes.push(edit.value);
            break;
        }
      }
      return Uint8Array.from(bytes);
    });
}

describe('every server frame parser', () => {
  it.each(Object.entries(PARSERS))('opcode %s survives random bytes', (opcode, parse) => {
    fc.assert(
      fc.property(fc.uint8Array({ maxLength: 96 }), (payload) => survives(() => parse(payload))),
      { numRuns: RUNS },
    );
    expect(Number(opcode)).toBeGreaterThan(0);
  });

  it('survives mutations of the kit’s server frames', () => {
    fc.assert(
      fc.property(fc.integer({ min: 0, max: serverSeeds.length - 1 }), mutated(serverSeeds.map((s) => s.payload)), (index, payload) => {
        const parse = PARSERS[serverSeeds[index]?.opcode ?? 0];
        return parse === undefined || survives(() => parse(payload));
      }),
      { numRuns: RUNS * 3 },
    );
  });
});

describe('the result-schema decoder', () => {
  it('survives random bytes behind a valid header', () => {
    fc.assert(
      fc.property(fc.uint8Array({ maxLength: 160 }), (tail) =>
        survives(() => decodeResultSchema(Uint8Array.from([0xff, 0x01, 0x01, 0, 0, 0, ...tail]))),
      ),
      { numRuns: RUNS },
    );
  });

  it('survives mutations of the kit’s schemas', () => {
    fc.assert(
      fc.property(mutated(schemaSeeds), (payload) => survives(() => decodeResultSchema(payload))),
      { numRuns: RUNS * 3 },
    );
  });
});

describe('the row decoder', () => {
  it('survives random rows for every kit schema', () => {
    fc.assert(
      fc.property(fc.integer({ min: 0, max: plans.length - 1 }), fc.uint8Array({ maxLength: 200 }), (index, document) =>
        survives(() => decodeRow(plans[index]!.plan, document)),
      ),
      { numRuns: RUNS },
    );
  });

  it('survives mutations of the kit’s rows', () => {
    const seeds = plans.flatMap((p, index) => p.rows.map((rowBytes) => ({ index, rowBytes })));
    fc.assert(
      fc.property(fc.integer({ min: 0, max: seeds.length - 1 }), mutated(seeds.map((s) => s.rowBytes)), (index, document) =>
        survives(() => decodeRow(plans[seeds[index]!.index]!.plan, document)),
      ),
      { numRuns: RUNS * 5 },
    );
  });

  it('refuses at once an array count far beyond its payload', () => {
    const nested = plans[1]!.plan;
    const document = fromHex(results.cases[1]!.rows[1]!);
    // Row 2 of the nested case has an empty [Scores]; claim two billion elements for it.
    const scoresOffset = new DataView(document.buffer).getInt32(1 + 4, true);
    const forged = document.slice();
    new DataView(forged.buffer).setInt32(scoresOffset, 0x7fffffff, true);
    const started = performance.now();
    expect(() => decodeRow(nested, forged)).toThrow(MnemicProtocolError);
    expect(performance.now() - started).toBeLessThan(100);
  });
});

describe('tagged values', () => {
  it('survive random bytes', () => {
    fc.assert(
      fc.property(fc.uint8Array({ minLength: 1, maxLength: 64 }), (bytes) => {
        bytes[0] = (bytes[0] ?? 0) % 16;
        return survives(() => {
          const reader = new ByteReader(bytes, 'value');
          readTaggedValue(reader, 'value');
          reader.end();
        });
      }),
      { numRuns: RUNS },
    );
  });
});

describe('the frame decoder', () => {
  const stream = Uint8Array.from(
    frames.frames.filter((f) => f.direction === 'server').flatMap((f) => [...frame(f.opcode, fromHex(f.payload))]),
  );

  it('cuts the same frames however the stream is split', () => {
    const whole = new FrameDecoder().push(stream);
    fc.assert(
      fc.property(fc.array(fc.integer({ min: 1, max: 40 }), { minLength: 1, maxLength: 200 }), (sizes) => {
        const decoder = new FrameDecoder();
        const cut = [];
        let at = 0;
        for (let i = 0; at < stream.length; i++) {
          const size = sizes[i % sizes.length] ?? 1;
          cut.push(...decoder.push(stream.subarray(at, at + size)));
          at += size;
        }
        expect(cut.map((f) => [f.opcode, [...f.payload]])).toEqual(whole.map((f) => [f.opcode, [...f.payload]]));
        return decoder.buffered === 0;
      }),
      { numRuns: 500 },
    );
  });

  it('survives random bytes', () => {
    fc.assert(
      fc.property(fc.array(fc.uint8Array({ maxLength: 32 }), { maxLength: 8 }), (chunks) =>
        survives(() => {
          const decoder = new FrameDecoder();
          for (const chunk of chunks) {
            decoder.push(chunk);
          }
          decoder.end();
        }),
      ),
      { numRuns: RUNS },
    );
  });
});

describe('the connection', () => {
  it('turns any bytes from the server into events, never into a thrown error', () => {
    const anyFrame = fc.record({
      opcode: fc.constantFrom(...Object.keys(PARSERS).map(Number), Opcode.Row, 0x60, 0x70, 0x00, 0xff),
      requestId: fc.integer({ min: 0, max: 4 }),
      body: fc.uint8Array({ maxLength: 40 }),
    });
    fc.assert(
      fc.property(fc.array(fc.oneof(anyFrame, fc.constant(null)), { maxLength: 12 }), (steps) => {
        const connection = new ProtocolConnection();
        connection.connect({ dbName: 'kit', user: 'sa', password: 'p' });
        connection.receive(frame(Opcode.Ok, connectOk(1)));
        connection.execute({ mql: 'A' });
        connection.execute({ mql: 'B' });
        for (const step of steps) {
          if (step === null) {
            connection.receiveEnd();
            continue;
          }
          const body = new Uint8Array(4 + step.body.length);
          new DataView(body.buffer).setUint32(0, step.requestId, true);
          body.set(step.body, 4);
          connection.receive(frame(step.opcode, body));
        }
        connection.pollEvents();
        return ['ready', 'faulted', 'ended', 'terminated'].includes(connection.phase);
      }),
      { numRuns: RUNS },
    );
  });
});
