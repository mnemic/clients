# SPDX-License-Identifier: Apache-2.0
"""The repository's own checks: which commands they are, that every check runs when one fails, and the documentation
lint and the release plan run for real against throwaway repositories, one that passes both and one that fails both.
The scripts' tests are never run from here, since they are these tests too."""

from __future__ import annotations

import io
import subprocess
import sys
import tempfile
import unittest
from collections.abc import Sequence
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

import check
import release
from release import PLACEHOLDER
from release_fixtures import commit, init_repository, write_tree

SCRIPTS = Path(__file__).resolve().parent
TESTS = "test_*.py"


class Recorder:
    """A runner that records each command and answers with the exit codes it is given, 0 for the rest."""

    def __init__(self, *codes: int) -> None:
        self.codes = list(codes)
        self.commands: list[tuple[str, ...]] = []

    def __call__(self, command: Sequence[str], cwd: Path) -> int:
        self.commands.append(tuple(command))
        return self.codes.pop(0) if self.codes else 0


class Capture:
    """A runner that runs each command and keeps what it printed, so the tests' own output stays quiet."""

    def __init__(self) -> None:
        self.output = ""

    def __call__(self, command: Sequence[str], cwd: Path) -> int:
        result = subprocess.run(list(command), cwd=cwd, capture_output=True, text=True, encoding="utf-8", check=False)
        self.output += result.stdout + result.stderr
        return result.returncode


def quietly(function, *args, **kwargs):  # type: ignore[no-untyped-def]
    out, err = io.StringIO(), io.StringIO()
    with redirect_stdout(out), redirect_stderr(err):
        result = function(*args, **kwargs)
    return result, out.getvalue(), err.getvalue()


class ChecksTest(unittest.TestCase):
    def test_the_checks_are_the_scripts_tests_the_lint_and_the_plan_against_the_base(self) -> None:
        root = Path("/repository")
        found = check.checks("feature-base", root)
        self.assertEqual(
            [entry.command for entry in found],
            [
                (sys.executable, "-m", "unittest", "discover", "--start-directory", str(SCRIPTS), "--pattern", TESTS),
                (sys.executable, str(SCRIPTS / "lint_docs.py"), str(root)),
                (sys.executable, str(SCRIPTS / "tag_releases.py"), "--root", str(root), "--base", "feature-base"),
            ],
        )
        self.assertEqual(
            [entry.name for entry in found],
            ["The scripts' tests", "The documentation lint", "What a merge into feature-base would release"],
        )

    def test_the_plan_runs_against_origin_main_unless_told_otherwise(self) -> None:
        runner = Recorder()
        code, _, _ = quietly(check.main, [], runner=runner)
        self.assertEqual(code, 0)
        self.assertEqual(runner.commands[-1][-2:], ("--base", "origin/main"))
        runner = Recorder()
        quietly(check.main, ["--base", "main"], runner=runner)
        self.assertEqual(runner.commands[-1][-2:], ("--base", "main"))

    def test_every_check_runs_when_one_fails_and_the_failures_are_named(self) -> None:
        runner = Recorder(1, 0, 1)
        code, out, err = quietly(check.main, ["--base", "main"], runner=runner)
        self.assertEqual(code, 1)
        self.assertEqual(len(runner.commands), 3)
        self.assertIn("== The documentation lint", out)
        self.assertEqual(err, "Checks failed:\nThe scripts' tests\nWhat a merge into main would release\n")

    def test_passes_when_every_check_passes(self) -> None:
        code, out, err = quietly(check.main, ["--base", "main"], runner=Recorder())
        self.assertEqual(code, 0)
        self.assertTrue(out.endswith("Every check passed.\n"))
        self.assertEqual(err, "")


class RepositoryTest(unittest.TestCase):
    """The lint and the plan, run as check.py runs them, on a repository in miniature with a release of python."""

    def setUp(self) -> None:
        self._directory = tempfile.TemporaryDirectory()
        self.root = Path(self._directory.name)
        init_repository(self.root)
        write_tree(self.root)
        commit(self.root, "Lay out the packages")

    def tearDown(self) -> None:
        self._directory.cleanup()

    def release_python(self, *, fill: bool) -> None:
        result = release.prepare(self.root, ["python"], bump="patch")
        release.write(self.root, result)
        if fill:
            path = self.root / release.BY_KEY["python"].changelog
            path.write_text(path.read_text(encoding="utf-8").replace(PLACEHOLDER, "Release python."), encoding="utf-8")
        commit(self.root, result.title)

    def run_lint_and_plan(self) -> tuple[list[str], str]:
        runner = Capture()
        found = check.checks("HEAD^1", self.root)[1:]
        failed, _, _ = quietly(check.run, found, self.root, runner)
        return failed, runner.output

    def test_a_release_whose_documents_and_changelog_are_in_order_passes(self) -> None:
        self.release_python(fill=True)
        failed, output = self.run_lint_and_plan()
        self.assertEqual(failed, [], output)
        self.assertIn("Documentation lint passed.", output)
        self.assertIn("python-v1.2.1", output)

    def test_an_adr_out_of_order_and_an_unfilled_changelog_fail(self) -> None:
        adr = self.root / "Design" / "Decisions" / "example.md"
        adr.parent.mkdir(parents=True)
        adr.write_text("# Example\n\n## Decision\n\nOne.\n\n## Context\n\nTwo.\n", encoding="utf-8")
        self.release_python(fill=False)
        failed, output = self.run_lint_and_plan()
        self.assertEqual(failed, ["The documentation lint", "What a merge into HEAD^1 would release"], output)
        self.assertIn("Design/Decisions/example.md:7: ADR section 'Context' is repeated or out of order", output)
        self.assertIn("error: python/CHANGELOG.md: the entry for 1.2.1 still says", output)


if __name__ == "__main__":
    unittest.main()
