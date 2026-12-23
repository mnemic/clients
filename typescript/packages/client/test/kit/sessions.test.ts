// SPDX-License-Identifier: Apache-2.0
// Every scenario of sessions.json without a raw step, of either kind, replayed against the protocol core: the frames the client
// writes, the outcomes it reports after each step and, on a malformed frame, the rule it faults the connection on.
import { describe, expect, it } from 'vitest';
import { askedFor } from '../support/kit.ts';
import { hasRawStep, replayOffline, sessions } from '../support/sessions.ts';

const replayed = sessions.scenarios.filter((scenario) => !hasRawStep(scenario) && askedFor(scenario));

describe('sessions.json against the protocol core', () => {
  it('holds client and server scenarios', () => {
    expect(replayed.filter((s) => s.kind === 'client').length).toBeGreaterThan(0);
    expect(replayed.filter((s) => s.kind === 'server').length).toBeGreaterThan(0);
  });

  it.each(replayed.map((scenario) => [`${scenario.kind}: ${scenario.name}`, scenario] as const))('%s', (_, scenario) => {
    const report = replayOffline(scenario);
    // A send the client's API never issues is not compared; only a CancelRequest naming no pending request is such a send.
    for (const skipped of report.notIssued) {
      expect(scenario.steps[skipped.step]?.send?.opcode, `${scenario.name}, step ${skipped.step}`).toBe(0x62);
    }
  });
});
