# SPDX-License-Identifier: Apache-2.0
"""Every pipeline a shell script of `scripts/` runs reads its writer's output to the end. The scripts run their bash
with -e and pipefail (`set -euo pipefail`): a reader that stops early, such as head, grep -q or grep -m, leaves a writer
that still has output to write to die of SIGPIPE (exit 141), which pipefail makes the pipeline's status, so the script
fails whenever the writer's output outruns the reader, as zipinfo's does under the Composer archive check on Ubuntu
24.04. A reader that keeps the first line reads them all instead (awk 'NR == 1'). The snippet cases prove the check
finds exactly the readers that stop early."""

from __future__ import annotations

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# What the check must find at least: the Composer archive check, which the PHP suite and a PHP release run.
EXPECTED = frozenset({"scripts/composer-archive.sh"})

# A pipe into a reader that exits before its input ends: head, grep that stops at a match, sed that quits.
EARLY_READER = re.compile(
    r"\|\s*(?:head\b|grep\s+(?:-[A-Za-z]*[qm]|--quiet\b|--silent\b|--max-count\b)|sed\b[^|\n]*[;{]\s*q\b)"
)


def early_readers(text: str) -> list[int]:
    """The 1-based lines of text that pipe into a reader that stops early, comments left out."""
    lines = []
    for number, line in enumerate(text.splitlines(), start=1):
        code = line.split("#", 1)[0] if line.lstrip().startswith("#") else line
        if EARLY_READER.search(code):
            lines.append(number)
    return lines


def sources() -> list[Path]:
    return sorted((ROOT / "scripts").glob("*.sh"))


class PipelineTest(unittest.TestCase):
    def test_no_script_pipes_into_a_reader_that_stops_early(self) -> None:
        found = sources()
        missing = EXPECTED - {path.relative_to(ROOT).as_posix() for path in found}
        self.assertEqual(missing, set(), "sanity: the scripts were found")
        violations = [
            f"{path.relative_to(ROOT).as_posix()}:{line}"
            for path in found
            for line in early_readers(path.read_text(encoding="utf-8"))
        ]
        self.assertEqual(violations, [], "read the writer's output to the end, as awk 'NR == 1' does")

    def test_the_check_finds_exactly_the_readers_that_stop_early(self) -> None:
        cases = {
            'top=$(zipinfo -1 "$archive" | head -n 1 | cut -d / -f 1)': 1,
            "docker logs mnemic 2>&1 | grep -q 'ready'": 1,
            "docker logs mnemic 2>&1 | grep -m1 -oE 'fingerprint [0-9A-F]{64}'": 1,
            "docker logs mnemic 2>&1 | grep --max-count=1 ready": 1,
            "sed -n 's/x/y/p' file | sed -n '1{p;q}'": 1,
            "top=$(zipinfo -1 \"$archive\" | awk -F/ 'NR == 1 { print $1 }')": 0,
            "docker logs mnemic 2>&1 | grep -oE 'fingerprint [0-9A-F]{64}' | awk 'NR == 1 { print $2 }'": 0,
            "grep -q ready log.txt": 0,
            "# A comment that says | head -n 1 is no pipeline.": 0,
        }
        for text, expected in cases.items():
            with self.subTest(text=text):
                self.assertEqual(len(early_readers(text)), expected)


if __name__ == "__main__":
    unittest.main()
