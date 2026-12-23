// SPDX-License-Identifier: Apache-2.0

//! Every scenario of `sessions.json` without a raw step, client and server kinds alike, replayed against the
//! protocol core, one core per connection (`conformance.md#how-a-client-passes`).

use mnemic_kit::{StepKind, int_of, replay_offline, sessions};

#[test]
fn every_scenario_replays_against_the_core() {
    let (_, scenarios) = sessions();
    let mut replayed = 0;
    let mut failures = Vec::new();
    for scenario in scenarios.iter().filter(|s| !s.has_raw_step() && s.asked_for) {
        replayed += 1;
        match replay_offline(scenario) {
            Err(e) => failures.push(format!("{}: {e}", scenario.name)),
            Ok(not_issued) => {
                // A CancelRequest for a request that awaits no answer is a frame the client never writes.
                for index in not_issued {
                    let StepKind::Send { frame, .. } = &scenario.steps[index].kind else {
                        unreachable!("only a send step is issued");
                    };
                    if int_of(&frame["opcode"]) != 0x62 {
                        failures.push(format!("{}: step {index} was not issued", scenario.name));
                    }
                }
            }
        }
    }
    assert!(replayed > 0, "sessions.json holds no scenario without a raw step");
    assert!(failures.is_empty(), "{} of {replayed} scenarios fail:\n{}", failures.len(), failures.join("\n\n"));
    println!("replayed {replayed} of {} scenarios", scenarios.len());
}
