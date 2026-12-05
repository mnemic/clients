# SPDX-License-Identifier: Apache-2.0
"""Runs the repository's own checks, those no language's suite runs, as the maintainer runs them before a merge.

`check.py [--base REV]` runs, in turn, the scripts' tests (every `test_*.py` of `scripts/`), the documentation lint
(`lint_docs.py`) and the release plan of the checked-out commit against REV (`tag_releases.py --base REV`), REV being
`origin/main` unless given, the commit a squash merge into main lands on: the plan lists the tags the merge would call
for and refuses what it would release wrongly, such as a changelog entry not filled in or a version file that disagrees
with versions.json. A failing check does not stop the next; each prints what it finds, and the script then names the
checks that failed under `Checks failed:` on standard error and exits with 1, or exits with 0. It reads the repository
and writes nothing, so fetch main and the tags first (`git fetch origin --tags`) and check spec/ out at its pin (`git
submodule update --init spec`), which the plan reads for a Java release.

The script needs only the Python standard library (3.11 or later) and git.
"""

from __future__ import annotations

import argparse
import subprocess
import sys
from collections.abc import Callable, Sequence
from dataclasses import dataclass
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
DEFAULT_BASE = "origin/main"

# Runs a command in a directory and answers with its exit code.
Runner = Callable[[Sequence[str], Path], int]


@dataclass(frozen=True)
class Check:
    """One check: what it is called and the command that runs it."""

    name: str
    command: tuple[str, ...]


def checks(base: str, root: Path) -> list[Check]:
    """The checks of the repository at `root`, in the order they run, the release plan against `base` last. The tests
    are always those of the scripts beside this one."""
    python = sys.executable
    return [
        Check(
            "The scripts' tests",
            (python, "-m", "unittest", "discover", "--start-directory", str(SCRIPTS), "--pattern", "test_*.py"),
        ),
        Check("The documentation lint", (python, str(SCRIPTS / "lint_docs.py"), str(root))),
        Check(
            f"What a merge into {base} would release",
            (python, str(SCRIPTS / "tag_releases.py"), "--root", str(root), "--base", base),
        ),
    ]


def _run(command: Sequence[str], cwd: Path) -> int:
    return subprocess.run(list(command), cwd=cwd, check=False).returncode


def run(selected: Sequence[Check], root: Path, runner: Runner = _run) -> list[str]:
    """Runs every check from `root`, a failure not stopping the next, and answers with the names of those that
    failed."""
    failed: list[str] = []
    for entry in selected:
        print(f"== {entry.name}", flush=True)
        if runner(entry.command, root) != 0:
            failed.append(entry.name)
    return failed


def main(argv: Sequence[str] | None = None, runner: Runner = _run) -> int:
    parser = argparse.ArgumentParser(
        description="Runs the scripts' tests, the documentation lint and the release plan against a base revision.",
        allow_abbrev=False,
    )
    parser.add_argument(
        "--base",
        default=DEFAULT_BASE,
        help=f"the revision a merge of the checked-out commit lands on (default: {DEFAULT_BASE})",
    )
    parser.add_argument("--root", type=Path, default=SCRIPTS.parent, help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    failed = run(checks(args.base, args.root), args.root, runner)
    if failed:
        print("Checks failed:", *failed, sep="\n", file=sys.stderr)
        return 1
    print("Every check passed.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
