// SPDX-License-Identifier: Apache-2.0
// The rules for several servers in random worlds (`GroupWorld`). MNEMIC_GROUP_STEPS sets the number of steps, a million for a long run,
// and MNEMIC_GROUP_SEED the first world, which a failure names.
import { describe, expect, it } from 'vitest';
import { GroupRules } from '../../src/groups/rules.ts';
import { groupId } from '../support/group-traces.ts';
import { GroupWorld } from '../support/group-world.ts';

const STEPS = Number(process.env['MNEMIC_GROUP_STEPS'] ?? 30_000);
const FIRST = Number(process.env['MNEMIC_GROUP_SEED'] ?? 1);
const STEPS_OF_A_WORLD = 200;

describe('the rules for several servers', () => {
  it('leave one address alone again once a server of no group stopped answering there', () => {
    const rules = new GroupRules({ given: [{ host: 'a.test', port: 1 }], group: groupId(1), random: () => 0 });
    rules.start(0);
    const [server] = rules.servers;
    if (server === undefined) {
      throw new Error('The rules know no server.');
    }
    rules.report(1, { server, address: server.address, check: null, through: false }, null);
    expect(rules.state).toBe('Split');
    rules.advance(10_001);
    const check = rules.take().find((decision) => decision.do === 'check');
    expect(check).toBeDefined();
    rules.notOpened(10_002, { server, address: server.address, check: check?.check ?? null, through: false }, new Error('refused'));
    // The client works as with any single server: nothing runs, and a call opens the address itself.
    expect([rules.state, rules.alone, rules.due]).toEqual(['Finding', true, null]);
    const ask = { reads: null, stalenessMs: null, after: null, database: '' };
    expect(rules.choose(10_003, ask, [0, 0]).answer).toMatchObject({ server });
  });

  it('hold in every random world', () => {
    let answered = 0;
    let rested = 0;
    for (let world = 0; world < STEPS / STEPS_OF_A_WORLD; world++) {
      try {
        const played = new GroupWorld(FIRST + world);
        while (played.steps < STEPS_OF_A_WORLD) {
          played.step();
        }
        answered += played.answered;
        rested += played.rested;
      } catch (error) {
        throw new Error(`World ${FIRST + world}: ${error instanceof Error ? error.message : String(error)}`, { cause: error });
      }
    }
    // The worlds do what they are for: calls get servers, and the client finds its way.
    expect(answered).toBeGreaterThan(STEPS / 40);
    expect(rested).toBeGreaterThan(STEPS / 400);
  }, 3_600_000);
});
