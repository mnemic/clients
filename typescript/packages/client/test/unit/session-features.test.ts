// SPDX-License-Identifier: Apache-2.0
// What a connection asks its server for and gives it: session parameters from the URL and the options, the features whose answers
// it reads, and what it makes of those answers.
import { describe, expect, it } from 'vitest';
import { connect, createClient, type ConnectOptions, type SessionParameter } from '../../src/index.ts';
import { buildConnect, framePayload } from '../../src/protocol/client-frames.ts';
import { Opcode } from '../../src/protocol/constants.ts';
import { FakeServer, requestIdOf } from '../support/fake-server.ts';
import { toHex } from '../support/kit.ts';
import { connectOk } from '../support/server-frames.ts';

const URL_TEXT = 'tcp://sa:secret@fake:5150/kit';

/** A server that answers a Connect of either opcode, and the options that connect to it. */
function serving(options: ConnectOptions = {}): { server: FakeServer; options: ConnectOptions; opened: () => number } {
  const server = new FakeServer();
  const fallback = server.onFrame;
  server.onFrame = (f, s) => {
    if (f.opcode === Opcode.ConnectWithSessionParameters) {
      s.send(Opcode.Ok, connectOk(requestIdOf(f.payload), 1));
    } else {
      fallback(f, s);
    }
  };
  let opened = 0;
  const transport = (): Promise<FakeServer> => {
    opened++;
    return Promise.resolve(server);
  };
  return { server, options: { heartbeatInterval: 0, transport, ...options }, opened: () => opened };
}

describe('session parameters at connect', () => {
  it('come from the URL and the options together, in the order of their names', async () => {
    const own: SessionParameter[] = [
      { name: 'Slow_Query_Threshold', value: '250ms' },
      { name: 'kit.p', value: 'x', optional: true },
    ];
    const { server, options } = serving({ sessionParameters: own });
    const opening = connect(`${URL_TEXT}?set.slow_query_threshold=250ms&set.a=1`, options);
    own.push({ name: 'late', value: 'y' });
    const db = await opening;
    const [sent] = server.framesOf(Opcode.ConnectWithSessionParameters);
    const parameters = [
      { name: 'a', value: '1' },
      { name: 'kit.p', value: 'x', optional: true },
      { name: 'Slow_Query_Threshold', value: '250ms' },
    ];
    const asked = buildConnect({ requestId: 1, dbName: 'kit', user: 'sa', password: 'secret', parameters });
    expect(toHex(sent!.payload)).toBe(toHex(framePayload(asked)));
    await db.close();
  });

  it.each<[string, SessionParameter[]]>([
    ['another value', [{ name: 'SLOW_QUERY_THRESHOLD', value: '1s' }]],
    ['the same value as optional', [{ name: 'slow_query_threshold', value: '250ms', optional: true }]],
    [
      'a name twice',
      [
        { name: 'a', value: '1' },
        { name: 'A', value: '1' },
      ],
    ],
    ['more than fits the Connect', ['b', 'c', 'd', 'e'].map((name) => ({ name, value: 'v'.repeat(4096) }))],
  ])('are refused before a socket opens for %s', async (_, sessionParameters) => {
    const { options, opened } = serving({ sessionParameters });
    const url = `${URL_TEXT}?set.slow_query_threshold=250ms`;
    await expect(connect(url, options)).rejects.toThrow(/session parameter|limit in force/u);
    expect(() => createClient(url, options)).toThrow(/session parameter|limit in force/u);
    expect(opened()).toBe(0);
  });
});
