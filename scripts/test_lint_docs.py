# SPDX-License-Identifier: Apache-2.0
"""The documentation lint against throwaway repositories: ADRs at, below and over the limit in their LF form, their
sections in order, out of order, repeated, unknown or missing, headings inside code fences, AGENTS.md files over the
limit at any depth, and files git ignores or the walk passes over."""

from __future__ import annotations

import io
import subprocess
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

import lint_docs
from lint_docs import CHARACTER_LIMIT

SECTIONS = ("Context", "Decision", "Consequences", "Rejected alternatives", "Implementation", "References")


def adr(*sections: str, body: str = "Text.") -> str:
    """An ADR of the sections given, each holding `body`."""
    return "# A decision\n" + "".join(f"\n## {section}\n\n{body}\n" for section in sections)


def padded(length: int, newline: str = "\n") -> str:
    """A complete ADR whose LF form is `length` characters, written with `newline` as its line end."""
    head = adr(*SECTIONS)
    filler = length - len(head) - 1
    text = head + "z" * filler + "\n"
    assert len(text) == length
    return text.replace("\n", newline)


class Repository(unittest.TestCase):
    """A fresh git work tree; the lint lists the files git tracks and those it would track, so nothing is committed."""

    def setUp(self) -> None:
        self._directory = tempfile.TemporaryDirectory()
        self.root = Path(self._directory.name)
        subprocess.run(["git", "init", "--quiet", str(self.root)], check=True)

    def tearDown(self) -> None:
        self._directory.cleanup()

    def write(self, path: str, text: str) -> None:
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_bytes(text.encode("utf-8"))

    def violations(self) -> list[str]:
        return lint_docs.check(self.root)

    def assertViolation(self, *fragments: str) -> None:
        found = self.violations()
        self.assertTrue(any(all(f in v for f in fragments) for v in found), f"no violation with {fragments}: {found}")

    def assertClean(self) -> None:
        self.assertEqual(self.violations(), [])


class AdrLength(Repository):
    def test_an_adr_at_the_limit_passes(self) -> None:
        self.write("Design/Decisions/at.md", padded(CHARACTER_LIMIT))
        self.assertClean()

    def test_an_adr_over_the_limit_fails_with_its_length(self) -> None:
        self.write("Design/Decisions/over.md", padded(CHARACTER_LIMIT + 1))
        self.assertViolation("Design/Decisions/over.md:", "40001 characters", "40000-character decision-record limit")

    def test_the_limit_counts_the_lf_form(self) -> None:
        # Its CRLF form is over the limit, its LF form at it: a checkout's line ends change no length.
        self.write("Design/Decisions/crlf.md", padded(CHARACTER_LIMIT, newline="\r\n"))
        self.assertClean()
        self.write("Design/Decisions/crlf.md", padded(CHARACTER_LIMIT + 1, newline="\r\n"))
        self.assertViolation("Design/Decisions/crlf.md:", "40001 characters")

    def test_the_limit_counts_utf16_code_units_as_the_engine_does(self) -> None:
        # U+1D11E is one code point and two UTF-16 code units, which the engine's lint counts.
        text = padded(CHARACTER_LIMIT).replace("z", "\U0001d11e", 1)
        self.write("Design/Decisions/astral.md", text)
        self.assertViolation("Design/Decisions/astral.md:", "40001 characters")

    def test_a_byte_order_mark_is_not_counted(self) -> None:
        self.write("Design/Decisions/bom.md", "﻿" + padded(CHARACTER_LIMIT))
        self.assertClean()

    def test_an_area_adr_is_held_to_the_limit(self) -> None:
        self.write("go/Docs/Decisions/area.md", padded(CHARACTER_LIMIT + 1))
        self.assertViolation("go/Docs/Decisions/area.md:", "40001 characters")

    def test_other_documentation_is_not_held_to_the_limit(self) -> None:
        self.write("Design/notes.md", padded(CHARACTER_LIMIT + 1))
        self.write("README.md", padded(CHARACTER_LIMIT + 1))
        self.assertClean()


class AdrSections(Repository):
    def test_every_section_in_order_passes(self) -> None:
        self.write("Design/Decisions/full.md", adr(*SECTIONS))
        self.assertClean()

    def test_the_optional_sections_may_be_left_out(self) -> None:
        self.write("Design/Decisions/short.md", adr("Context", "Decision", "References"))
        self.write("Design/Decisions/shortest.md", adr("Context", "Decision"))
        self.assertClean()

    def test_a_section_out_of_order_fails_at_its_line(self) -> None:
        self.write("Design/Decisions/order.md", adr("Context", "Decision", "References", "Consequences"))
        self.assertViolation(
            "Design/Decisions/order.md:15:", "ADR section 'Consequences' is repeated or out of order", "the order is"
        )

    def test_a_repeated_section_fails(self) -> None:
        self.write("Design/Decisions/twice.md", adr("Context", "Decision", "Decision", "References"))
        self.assertViolation("Design/Decisions/twice.md:11:", "ADR section 'Decision' is repeated or out of order")

    def test_a_section_outside_the_six_fails(self) -> None:
        self.write("Design/Decisions/unknown.md", adr("Context", "Decision", "Open questions", "References"))
        self.assertViolation(
            "Design/Decisions/unknown.md:11:",
            "ADR section 'Open questions' is not one of: Context, Decision, Consequences, Rejected alternatives, "
            "Implementation, References",
        )

    def test_a_section_named_in_another_case_is_outside_the_six(self) -> None:
        self.write("Design/Decisions/case.md", adr("Context", "Decision", "Rejected Alternatives"))
        self.assertViolation("Design/Decisions/case.md:", "ADR section 'Rejected Alternatives' is not one of")

    def test_a_missing_context_fails(self) -> None:
        self.write("Design/Decisions/no-context.md", adr("Decision", "References"))
        self.assertViolation("Design/Decisions/no-context.md:", "an ADR states its Context and its Decision")

    def test_a_missing_decision_fails(self) -> None:
        self.write("Design/Decisions/no-decision.md", adr("Context", "Consequences"))
        self.assertViolation("Design/Decisions/no-decision.md:", "an ADR states its Context and its Decision")

    def test_subsections_and_the_title_are_no_sections(self) -> None:
        self.write(
            "Design/Decisions/nested.md",
            adr("Context", "Decision").replace("## Decision\n", "## Decision\n\n### A part of it\n\n#### Its detail\n"),
        )
        self.assertClean()

    def test_a_heading_inside_a_code_fence_is_no_section(self) -> None:
        fenced = "```markdown\n## Open questions\n## Context\n```\n\n~~~\n## Decision\n~~~\n"
        self.write("Design/Decisions/fenced.md", adr("Context", "Decision", "References", body=fenced))
        self.assertClean()

    def test_a_decision_only_inside_a_code_fence_is_missing(self) -> None:
        self.write("Design/Decisions/only-fenced.md", adr("Context", body="```\n## Decision\n```"))
        self.assertViolation("Design/Decisions/only-fenced.md:", "an ADR states its Context and its Decision")

    def test_trailing_white_space_after_a_section_name_is_allowed(self) -> None:
        self.write("Design/Decisions/trailing.md", adr(*SECTIONS).replace("## Context\n", "## Context  \n"))
        self.assertClean()

    def test_a_crlf_adr_reads_its_sections(self) -> None:
        self.write("Design/Decisions/crlf.md", adr(*SECTIONS).replace("\n", "\r\n"))
        self.assertClean()


class AgentsLength(Repository):
    def test_an_agents_file_at_the_limit_passes(self) -> None:
        self.write("AGENTS.md", "a" * (CHARACTER_LIMIT - 1) + "\n")
        self.assertClean()

    def test_an_agents_file_over_the_limit_fails_at_any_depth(self) -> None:
        self.write("AGENTS.md", "a" * CHARACTER_LIMIT + "\n")
        self.write("php/AGENTS.md", "bb\r\n" * 13_334)
        found = self.violations()
        self.assertIn("AGENTS.md: 40001 characters exceeds the 40000-character navigation-index limit", found)
        self.assertIn("php/AGENTS.md: 40002 characters exceeds the 40000-character navigation-index limit", found)

    def test_an_agents_file_is_counted_in_its_lf_form(self) -> None:
        self.write("go/AGENTS.md", "c\r\n" * 20_000)
        self.assertClean()

    def test_a_file_git_ignores_is_not_checked(self) -> None:
        self.write(".gitignore", "node_modules/\n")
        self.write("typescript/node_modules/dependency/AGENTS.md", "d" * (CHARACTER_LIMIT + 1))
        self.write("typescript/node_modules/dependency/Docs/Decisions/theirs.md", padded(CHARACTER_LIMIT + 1))
        self.assertClean()

    def test_a_tracked_file_deleted_from_the_work_tree_is_not_read(self) -> None:
        self.write("java/AGENTS.md", "e\n")
        subprocess.run(["git", "-c", "core.autocrlf=false", "-C", str(self.root), "add", "java/AGENTS.md"], check=True)
        (self.root / "java/AGENTS.md").unlink()
        self.assertClean()


class Walk(unittest.TestCase):
    """Outside a git work tree, as in a source archive, the lint walks the tree and passes over build output and the
    pinned manual, which its own repository's lint holds."""

    def setUp(self) -> None:
        self._directory = tempfile.TemporaryDirectory()
        self.root = Path(self._directory.name)

    def tearDown(self) -> None:
        self._directory.cleanup()

    def write(self, path: str, text: str) -> None:
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text, encoding="utf-8")

    def test_the_walk_checks_what_git_would_list(self) -> None:
        self.write("AGENTS.md", "a" * (CHARACTER_LIMIT + 1))
        self.write("Design/Decisions/order.md", adr("Decision", "Context"))
        found = lint_docs.check(self.root)
        self.assertIn("AGENTS.md: 40001 characters exceeds the 40000-character navigation-index limit", found)
        self.assertTrue(any("Design/Decisions/order.md:7: ADR section 'Context'" in v for v in found), found)

    def test_the_walk_passes_over_build_output_and_the_manual(self) -> None:
        for directory in ("spec", "typescript/node_modules/x", "php/vendor/x", "rust/target/x", "python/.venv/x"):
            self.write(f"{directory}/AGENTS.md", "a" * (CHARACTER_LIMIT + 1))
        self.write("spec/Design/Decisions/theirs.md", adr("Decision"))
        self.assertEqual(lint_docs.check(self.root), [])


class Command(Repository):
    def run_main(self) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            status = lint_docs.main([str(self.root)])
        return status, out.getvalue(), err.getvalue()

    def test_a_clean_repository_exits_with_zero(self) -> None:
        self.write("AGENTS.md", "Rules.\n")
        self.write("Design/Decisions/fine.md", adr(*SECTIONS))
        status, out, err = self.run_main()
        self.assertEqual((status, err), (0, ""))
        self.assertIn("Documentation lint passed.", out)

    def test_violations_exit_with_one_each_on_its_line_in_order(self) -> None:
        self.write("Design/Decisions/b.md", adr("Decision"))
        self.write("Design/Decisions/a.md", adr("Context", "Decision", "Status"))
        status, out, err = self.run_main()
        self.assertEqual((status, out), (1, ""))
        lines = err.splitlines()
        self.assertEqual(lines[0], "Documentation lint failed:")
        self.assertEqual(lines[1:], sorted(lines[1:]))
        self.assertEqual(len(lines), 3)


if __name__ == "__main__":
    unittest.main()
