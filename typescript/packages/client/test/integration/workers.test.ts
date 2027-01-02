// SPDX-License-Identifier: Apache-2.0
// The Workers entry inside workerd, through Miniflare, against the live test server: the connection over cloudflare:sockets,
// the pool, transactions, batches and cancellation, and the TLS options Workers cannot honour refused; and against scripted servers
// of a group, one of them frozen.
import { fileURLToPath } from 'node:url';
import { Miniflare } from 'miniflare';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { readKit } from '../support/kit.ts';
import { ScriptedGroup, type GroupKit, type Scenario } from '../support/scripted-group.ts';
import { required } from './support.ts';

const packageRoot = fileURLToPath(new URL('../../', import.meta.url));
let worker: Miniflare;

interface Answer {
  readonly ok: boolean;
  readonly value?: Record<string, unknown>;
  readonly name?: string;
  readonly message?: string;
}

async function run(scenario: string): Promise<Record<string, unknown>> {
  const response = await worker.dispatchFetch(`http://worker/${scenario}`);
  const answer = (await response.json()) as Answer;
  if (!answer.ok) {
    throw new Error(`The ${scenario} scenario failed in workerd: ${answer.name ?? ''} ${answer.message ?? ''}`);
  }
  return answer.value ?? {};
}

beforeAll(async () => {
  worker = new Miniflare({
    modules: true,
    modulesRoot: packageRoot,
    scriptPath: fileURLToPath(new URL('../workers/worker.js', import.meta.url)),
    modulesRules: [{ type: 'ESModule', include: ['**/*.js'] }],
    compatibilityDate: '2026-08-01',
    bindings: { MNEMIC_TEST_URL: required('MNEMIC_TEST_URL'), MNEMIC_TEST_TLS_URL: required('MNEMIC_TEST_TLS_URL') },
  });
  await worker.ready;
});

afterAll(async () => {
  await worker.dispose();
});

describe('the Workers entry in workerd', () => {
  it('connects over cloudflare:sockets, pings and runs statements with typed parameters', async () => {
    const value = await run('connection');
    expect(value).toMatchObject({ ping: true, listKind: 'rows' });
    expect(value['rows']).toEqual([
      { Value: '0n', Seven: 7, Dec: '1.50', At: '2024-06-15T10:00:00.0000000+02:00' },
      { Value: '1n', Seven: 7, Dec: '1.50', At: '2024-06-15T10:00:00.0000000+02:00' },
      { Value: '2n', Seven: 7, Dec: '1.50', At: '2024-06-15T10:00:00.0000000+02:00' },
    ]);
  });

  it('pools connections and runs transactions, batches and a cancellation', async () => {
    const value = await run('pool');
    expect(value).toMatchObject({
      batch: ['1n', '1n'],
      batchFailure: { index: 1, code: 'UNIQUE_VIOLATION' },
      cancelled: 'AbortError',
      ids: [1, 2, 3],
    });
  });

  it.each(['fingerprint', 'urlFingerprint'])(
    'refuses a certificate fingerprint, which Workers cannot check, given by %s',
    async (scenario) => {
      const value = await run(scenario);
      expect(value).toMatchObject({ refused: true, name: 'TypeError' });
      expect(String(value['message'])).toMatch(/cannot check a fingerprint/u);
    },
  );

  it('asks the next server beside one that accepts connections and never answers', async () => {
    const kit = readKit('groups.json') as GroupKit & { readonly scenarios: readonly Scenario[] };
    const scenario = kit.scenarios.find(({ name }) => name === 'a server that accepts and never answers');
    if (scenario === undefined) {
      throw new Error('The kit has no frozen server.');
    }
    const group = new ScriptedGroup(scenario, kit);
    await group.listen();
    try {
      const url = encodeURIComponent(group.addressed(scenario.url));
      const { took } = (await run(`severalServers?url=${url}`)) as { took: [number, number] };
      // The second of the frozen one, and once it is known no more than the statement itself; it was 15 s, and the call failed.
      expect(took[0]).toBeGreaterThanOrEqual(900);
      expect(took[0]).toBeLessThan(5_000);
      expect(took[1]).toBeLessThan(900);
      expect(group.server('c').received.map(({ word }) => word)).toEqual(['WORK', 'WORK']);
      await expect.poll(() => group.server('a').sessions.size).toBe(0);
    } finally {
      await group.close();
    }
  });

  it('refuses a self-signed certificate no public authority issued', async () => {
    expect(await run('selfSigned')).toMatchObject({ refused: true, name: 'MnemicConnectionError', reason: 'tls-failed' });
  });
});
