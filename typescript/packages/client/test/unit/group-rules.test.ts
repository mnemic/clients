// SPDX-License-Identifier: Apache-2.0
// The rules for several servers in random worlds (`GroupWorld`). MNEMIC_GROUP_STEPS sets the number of steps, a million for a long run,
// and MNEMIC_GROUP_SEED the first world, which a failure names.
import { describe, expect, it } from 'vitest';
import { GroupRules } from '../../src/groups/rules.ts';
import { GROUP_TIMERS } from '../../src/groups/timers.ts';
import { groupId, TracePlayer, type Trace } from '../support/group-traces.ts';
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

  it('let the pause of a call end while it opens a connection elsewhere', () => {
    // A pause that is over and stays due would have the rules turn in place at the last step.
    const flags = ['reads', 'staleReads'];
    const steps = [
      { at: 0, start: true, then: { check: ['a', 'b'] } },
      { at: 1, report: { from: 'a', epoch: 7, flags: ['writes', ...flags] }, then: { writable: 'a' } },
      { at: 2, report: { from: 'b', epoch: 7, flags, writable: 'a' }, then: { states: { b: 'Up' } } },
      { at: 3, choose: { call: 1, reads: 'prefer-read-only' }, then: { chosen: { 1: 'b' } } },
      { at: 4, failed: { server: 'b', by: 'connectBusy', call: 1 }, then: { chosen: { 1: 'a' } } },
      { at: 100, wait: true, then: { chosen: {} } },
    ];
    const trace = { name: 'a pause that ends while the call opens elsewhere', given: ['a', 'b'], servers: ['a', 'b'], steps };
    new TracePlayer(trace, GROUP_TIMERS).play();
  });

  it('leave a server alone for its pause, whoever a read may go to', () => {
    const flags = ['reads', 'staleReads'];
    const known = [
      { at: 0, start: true, then: { check: ['a', 'b', 'c'] } },
      { at: 1, report: { from: 'a', epoch: 7, flags: ['writes', ...flags] }, then: { writable: 'a' } },
      { at: 2, report: { from: 'b', epoch: 7, flags, writable: 'a' }, then: {} },
    ];
    const busy = (at: number, server: string, chosen: string): object => ({
      at,
      failed: { server, by: 'connectBusy', call: 1 },
      then: { chosen: { 1: chosen } },
    });
    const readOnly = [
      ...known,
      { at: 2, report: { from: 'c', epoch: 7, flags, writable: 'a' }, then: {} },
      { at: 3, choose: { call: 1, reads: 'read-only' }, then: { chosen: { 1: 'b' } } },
      busy(4, 'b', 'c'),
      // Nobody said that they do not serve it, so it does not go to the one that takes writes.
      busy(6, 'c', 'wait'),
      { at: 23, wait: true, then: { chosen: {} } },
      { at: 24, wait: true, then: { chosen: { 1: 'b' } } },
    ];
    const preferred = [
      ...known,
      { at: 2, failed: { server: 'c', by: 'opening' }, then: {} },
      { at: 3, choose: { call: 1, reads: 'prefer-read-only' }, then: { chosen: { 1: 'b' } } },
      busy(4, 'b', 'a'),
      busy(6, 'a', 'wait'),
      { at: 23, wait: true, then: { chosen: {} } },
      { at: 24, wait: true, then: { chosen: { 1: 'b' } } },
    ];
    for (const [name, steps] of Object.entries({ readOnly, preferred })) {
      new TracePlayer({ name, given: ['a', 'b', 'c'], servers: ['a', 'b', 'c'], steps } as unknown as Trace, GROUP_TIMERS).play();
    }
  });

  it('leave a server that carried a call on alone for the pause too', () => {
    const steps = [
      { at: 0, start: true, then: { check: ['a', 'b'] } },
      { at: 1, report: { from: 'b', epoch: 7, flags: [], writable: 'a' }, then: { states: { b: 'Up' } } },
      { at: 2, failed: { server: 'a', by: 'opening' }, then: { states: { a: 'Down' } } },
      { at: 10, choose: { call: 1 }, then: { chosen: { 1: { through: 'b' } } } },
      { at: 11, left: { call: 1 }, then: {} },
      { at: 20, ended: { call: 1, next: 'changed', unit: 0.5 }, then: { pauseMs: 10 } },
      { at: 20, choose: { call: 2, goesOnFrom: 1 }, then: { chosen: { 2: 'wait' } } },
      { at: 29, wait: true, then: { chosen: {} } },
      { at: 30, wait: true, then: { chosen: { 2: { through: 'b' } } } },
    ];
    new TracePlayer({ name: 'a pause for a server that carries on', given: ['a', 'b'], servers: ['a', 'b'], steps }, GROUP_TIMERS).play();
  });

  it('have a call carried on by a server it failed on only when no other can, also once the pause for that one is over', () => {
    const steps = [
      { at: 0, start: true, then: {} },
      { at: 1, report: { from: 'b', epoch: 7, flags: [], writable: 'a' }, then: {} },
      { at: 2, report: { from: 'c', epoch: 7, flags: [], writable: 'a' }, then: {} },
      { at: 3, failed: { server: 'a', by: 'opening' }, then: { states: { a: 'Down' } } },
      { at: 10, choose: { call: 1 }, then: { chosen: { 1: { through: 'b' } } } },
      { at: 11, left: { call: 1 }, then: {} },
      { at: 20, ended: { call: 1, next: 'changed', unit: 0.5 }, then: { pauseMs: 10 } },
      { at: 40, choose: { call: 2, goesOnFrom: 1 }, then: { chosen: { 2: { through: 'c' } } } },
      { at: 41, choose: { call: 3, failedOn: ['b', 'c'] }, then: { chosen: { 3: { through: 'b' } } } },
    ];
    const servers = ['a', 'b', 'c'];
    new TracePlayer({ name: 'carried on by one it did not fail on', given: servers, servers, steps }, GROUP_TIMERS).play();
  });

  it('have a suspect server checked at once, though its next watch was to wait', () => {
    const flags = ['reads', 'staleReads'];
    const steps = [
      { at: 0, start: true, then: { check: ['a', 'b'] } },
      { at: 1, report: { from: 'a', epoch: 7, flags: ['writes', ...flags] }, then: { writable: 'a' } },
      { at: 2, report: { from: 'b', epoch: 7, flags, writable: 'a' }, then: {} },
      { at: 2_000, failed: { server: 'a', by: 'watchEnded' }, then: { check: ['a'] } },
      { at: 2_003, failed: { server: 'a', by: 'connectBusy' }, then: { states: { a: 'Up' }, check: [] } },
      { at: 2_503, wait: true, then: { check: ['a'] } },
      { at: 2_504, failed: { server: 'a', by: 'connectBusy' }, then: { states: { a: 'Up' }, check: [] } },
      { at: 3_100, failed: { server: 'a', by: 'ended' }, then: { states: { a: 'Suspect' }, check: ['a'], probe: ['a'] } },
      { at: 3_101, failed: { server: 'a', by: 'opening' }, then: { states: { a: 'Down' }, check: [] } },
      { at: 3_601, wait: true, then: { check: ['a'] } },
    ];
    new TracePlayer({ name: 'a suspect server whose watch waits', given: ['a', 'b'], servers: ['a', 'b'], steps }, GROUP_TIMERS).play();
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
