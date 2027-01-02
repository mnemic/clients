# SPDX-License-Identifier: Apache-2.0
"""Every scenario of the kit's `sessions.json` without a raw step, client and server kinds alike, replayed offline
through the protocol core: the frames it writes and the outcomes it reaches."""

from __future__ import annotations

from typing import Any

import pytest

from support.kit import asked_for
from support.sessions import SCENARIOS, has_raw_step, replay

REPLAYED = [scenario for scenario in SCENARIOS if not has_raw_step(scenario) and asked_for(scenario)]


def _ids(scenario: dict[str, Any]) -> str:
    return f"{scenario['kind']}: {scenario['name']}"


def test_the_kit_has_scenarios_of_both_kinds() -> None:
    kinds = {scenario["kind"] for scenario in REPLAYED}
    assert kinds == {"client", "server"}


@pytest.mark.parametrize("scenario", REPLAYED, ids=_ids)
def test_scenario_replays_through_the_core(scenario: dict[str, Any]) -> None:
    replay(scenario)
