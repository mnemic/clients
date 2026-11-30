# SPDX-License-Identifier: Apache-2.0
"""Holds the repository's decision records and agent instructions to the limits the Mnemic engine's documentation lint
(`Scripts/lint-documentation.ps1`) holds its own to.

An ADR, a Markdown file under `Design/Decisions/` or an area's `Docs/Decisions/`, records one decision: its sections
are `Context`, `Decision`, `Consequences`, `Rejected alternatives`, `Implementation` and `References`, in that order,
each at most once, the first two required and no other `##` section beside them, headings inside a code fence not
counted. It is at most 40,000 characters, since member-level behaviour is stated once, by the owning code's doc
comments, and an ADR that outgrows the limit carries a second copy of the code. An `AGENTS.md`, which an agent loads
into every session working in its directory, is a navigation index and is held to the same 40,000 characters.

Both limits count the committed LF form, so a checkout with CRLF line ends measures the same length, and count UTF-16
code units without a byte order mark, as the engine's lint counts a .NET string, so a file measures the same in both
repositories. The files checked are those git tracks and those it would track, the untracked files `.gitignore` leaves
in included; outside a git work tree the tree is walked, past build output, installed packages and the pinned manual
`spec/`, which mnemic/docs lints.

`lint_docs.py [ROOT]` checks ROOT, by default the repository holding this script, prints each violation on a line of
its own under `Documentation lint failed:` to standard error and exits with 1, or exits with 0. The script needs only
the Python standard library (3.11 or later) and git.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
from collections.abc import Iterator, Sequence
from pathlib import Path

CHARACTER_LIMIT = 40_000
ADR_SECTIONS = ("Context", "Decision", "Consequences", "Rejected alternatives", "Implementation", "References")
REQUIRED_SECTIONS = ("Context", "Decision")

_ADR = re.compile(r"^Design/Decisions/|/Docs/Decisions/")
_FENCE = re.compile(r"^\s*(```|~~~)")
_SECTION = re.compile(r"^## (.+?)\s*$")
# Build output, installed packages, tool state and the pinned manual hold no documentation of this repository; git's
# listing leaves them out through .gitignore, and the walk outside a work tree by these names.
_WALK_SKIPPED = frozenset(
    {
        ".claude",
        ".git",
        ".gradle",
        ".venv",
        "__pycache__",
        "bin",
        "build",
        "dist",
        "node_modules",
        "obj",
        "target",
        "vendor",
    }
)
_WALK_SKIPPED_AT_ROOT = frozenset({"spec"})


def check(root: Path) -> list[str]:
    """Every violation of the documentation rules in the tree at `root`, sorted, each naming its file (and the line, for
    a section) relative to `root` with `/` separators."""
    violations: set[str] = set()
    for relative in _documents(root):
        is_agents = relative.rsplit("/", 1)[-1] == "AGENTS.md"
        is_adr = _ADR.search(relative) is not None
        if not (is_agents or is_adr):
            continue
        text = _lf_text(root / relative)
        if is_agents:
            violations.update(_agents_violations(relative, text))
        if is_adr:
            violations.update(_adr_violations(relative, text))
    return sorted(violations)


def _lf_text(path: Path) -> str:
    # utf-8-sig drops a byte order mark, as .NET's ReadAllText does, which also reads an undecodable byte as U+FFFD.
    return path.read_bytes().decode("utf-8-sig", errors="replace").replace("\r\n", "\n")


def _length(text: str) -> int:
    """The text's length in UTF-16 code units, the length the engine's lint reads from a .NET string."""
    return len(text.encode("utf-16-le", errors="surrogatepass")) // 2


def _agents_violations(relative: str, text: str) -> Iterator[str]:
    length = _length(text)
    if length > CHARACTER_LIMIT:
        yield f"{relative}: {length} characters exceeds the {CHARACTER_LIMIT}-character navigation-index limit"


def _adr_violations(relative: str, text: str) -> Iterator[str]:
    length = _length(text)
    if length > CHARACTER_LIMIT:
        yield (
            f"{relative}: {length} characters exceeds the {CHARACTER_LIMIT}-character decision-record limit; "
            "member-level detail belongs in the owning code's doc comments"
        )
    order = ", ".join(ADR_SECTIONS)
    in_fence = False
    last = -1
    found: set[str] = set()
    for number, line in enumerate(text.split("\n"), start=1):
        if _FENCE.match(line):
            in_fence = not in_fence
        heading = _SECTION.match(line)
        if in_fence or heading is None:
            continue
        section = heading.group(1)
        found.add(section)
        if section not in ADR_SECTIONS:
            yield f"{relative}:{number}: ADR section '{section}' is not one of: {order}"
        elif ADR_SECTIONS.index(section) <= last:
            yield f"{relative}:{number}: ADR section '{section}' is repeated or out of order; the order is {order}"
        else:
            last = ADR_SECTIONS.index(section)
    if not found.issuperset(REQUIRED_SECTIONS):
        yield f"{relative}: an ADR states its Context and its Decision"


def _documents(root: Path) -> Iterator[str]:
    """The Markdown files of the tree, relative to `root`: git's listing in a work tree, else a walk."""
    listed = _git_listed(root)
    if listed is None:
        yield from _walked(root)
        return
    for relative in listed:
        if (root / relative).is_file():
            yield relative


def _git_listed(root: Path) -> list[str] | None:
    try:
        result = subprocess.run(
            ["git", "-C", str(root), "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "*.md"],
            capture_output=True,
            check=False,
        )
    except OSError:
        return None
    if result.returncode != 0:
        return None
    # git lists the paths relative to the directory -C names, also when ROOT is only a part of a larger work tree.
    return sorted({entry.decode("utf-8") for entry in result.stdout.split(b"\0") if entry})


def _walked(root: Path) -> Iterator[str]:
    for directory, subdirectories, files in os.walk(root):
        here = Path(directory)
        at_root = here == root
        subdirectories[:] = sorted(
            name
            for name in subdirectories
            if name not in _WALK_SKIPPED and not (at_root and name in _WALK_SKIPPED_AT_ROOT)
        )
        for name in sorted(files):
            if name.endswith(".md"):
                yield (here / name).relative_to(root).as_posix()


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Holds the ADRs and AGENTS.md files to the engine's documentation limits.", allow_abbrev=False
    )
    parser.add_argument(
        "root",
        nargs="?",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="the repository to check (default: the one holding this script)",
    )
    arguments = parser.parse_args(argv)
    violations = check(arguments.root)
    if violations:
        print("Documentation lint failed:", *violations, sep="\n", file=sys.stderr)
        return 1
    print("Documentation lint passed.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
