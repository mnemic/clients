# SPDX-License-Identifier: Apache-2.0
"""The tag workflow's plan against throwaway repositories: one package, linked packages, out-of-order versions,
re-tags, unfilled changelogs, versions edited by hand and a Java release against the version its pinned guide states."""

from __future__ import annotations

import io
import json
import re
import shutil
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

import release
import tag_releases
from release import PLACEHOLDER, ReleaseError
from release_fixtures import commit, git, init_repository, java_guide, write_java_guide, write_tree


class Repository(unittest.TestCase):
    def setUp(self) -> None:
        self._directory = tempfile.TemporaryDirectory()
        self.root = Path(self._directory.name)
        init_repository(self.root)
        write_tree(self.root)
        self.base = commit(self.root, "Lay out the packages")

    def tearDown(self) -> None:
        self._directory.cleanup()

    def tag(self, name: str, revision: str = "HEAD") -> None:
        git(self.root, "tag", name, revision)

    def prepare(self, *names: str, fill: bool = True, guide: bool = True, **options: object) -> None:
        """Commits a release as the release pull request's merge lands it, its changelog entries filled in and, for a
        Java release, the spec pin moved to a manual whose guide states the new version unless `guide` is false."""
        result = release.prepare(self.root, names, **options)  # type: ignore[arg-type]
        release.write(self.root, result)
        if guide and "java" in result.versions:
            write_java_guide(self.root, str(result.versions["java"]))
        if fill:
            for key in result.versions:
                path = self.root / release.BY_KEY[key].changelog
                path.write_text(
                    path.read_text(encoding="utf-8").replace(PLACEHOLDER, f"Release {key}."), encoding="utf-8"
                )
        commit(self.root, result.title)

    def plan(self) -> list[tag_releases.Tag]:
        return tag_releases.plan(self.root, "HEAD^1")

    def tags(self) -> list[str]:
        return [tag.tag for tag in self.plan()]

    def refused(self, pattern: str) -> None:
        with self.assertRaisesRegex(ReleaseError, pattern):
            self.plan()


class PlanTest(Repository):
    def test_a_commit_that_releases_nothing(self) -> None:
        (self.root / "go/doc.go").write_text("package mnemic\n", encoding="utf-8")
        commit(self.root, "Document the package")
        self.assertEqual(self.plan(), [])

    def test_the_commit_that_brings_versions_json_releases_nothing(self) -> None:
        self.tearDown()
        self._directory = tempfile.TemporaryDirectory()
        self.root = Path(self._directory.name)
        init_repository(self.root)
        (self.root / "README.md").write_text("# Mnemic clients\n", encoding="utf-8")
        commit(self.root, "Start the repository")
        write_tree(self.root)
        commit(self.root, "Add versions.json")
        self.assertEqual(self.plan(), [])

    def test_one_package(self) -> None:
        self.tag("python-v1.2.0", self.base)
        self.prepare("python", bump="minor")
        [tag] = self.plan()
        self.assertEqual((tag.package, tag.version, tag.tag, tag.exists), ("python", "1.3.0", "python-v1.3.0", False))
        self.assertEqual(tag.title, "Python client 1.3.0")
        self.assertEqual(tag.notes, "- Release python.\n")

    def test_the_first_release_of_every_package(self) -> None:
        self.tearDown()
        self._directory = tempfile.TemporaryDirectory()
        self.root = Path(self._directory.name)
        init_repository(self.root)
        write_tree(self.root, {key: "0.1.0" for key in release.BY_KEY})
        commit(self.root, "Lay out the packages")
        self.prepare(*release.BY_KEY, version="1.0.0")
        self.assertEqual(
            self.tags(),
            [
                "typescript-client-v1.0.0",
                "typescript-codegen-v1.0.0",
                "python-v1.0.0",
                "go/v1.0.0",
                "go/otel/v1.0.0",
                "java-v1.0.0",
                "rust-v1.0.0",
                "php-v1.0.0",
            ],
        )

    def test_the_client_is_tagged_before_the_code_generator_it_releases(self) -> None:
        self.prepare("typescript-client", bump="minor")
        self.assertEqual(self.tags(), ["typescript-client-v1.3.0", "typescript-codegen-v1.2.1"])
        notes = {tag.package: tag.notes for tag in self.plan()}
        self.assertEqual(notes["typescript-codegen"], "- Depends on the TypeScript client 1.3.0.\n")

    def test_the_go_module_is_tagged_before_the_otel_module(self) -> None:
        self.prepare("go/otel", "go", bump="minor")
        self.assertEqual(self.tags(), ["go/v1.2.0", "go/otel/v1.2.0"])

    def test_otel_alone_needs_its_go_release_tagged(self) -> None:
        self.prepare("go/otel", bump="patch")
        self.refused(r"go/otel names go 1\.1\.0, which is not tagged and not released by this commit")
        self.tag("go/v1.1.0", self.base)
        self.assertEqual(self.tags(), ["go/otel/v1.1.1"])

    def test_the_code_generator_alone_needs_its_client_tagged(self) -> None:
        self.prepare("typescript-codegen", bump="patch")
        self.refused(r"typescript-codegen names typescript-client 1\.2\.0, which is not tagged")
        self.tag("typescript-client-v1.2.0", self.base)
        self.assertEqual(self.tags(), ["typescript-codegen-v1.2.1"])


class RefusalTest(Repository):
    def test_a_version_not_above_the_last_tag(self) -> None:
        self.tag("java-v1.4.0", self.base)
        self.prepare("java", version="1.3.0")
        self.refused(r"java 1\.3\.0 is not above its last release, 1\.4\.0")

    def test_a_version_tagged_at_another_commit(self) -> None:
        self.tag("java-v1.3.0", self.base)
        self.prepare("java", version="1.3.0")
        self.refused(r"java-v1\.3\.0 already exists, at [0-9a-f]{12}; a version is released once")

    def test_a_tag_at_this_commit_is_kept_and_its_release_drafted_again(self) -> None:
        self.prepare("java", version="1.3.0")
        self.tag("java-v1.3.0")
        [tag] = self.plan()
        self.assertTrue(tag.exists)

    def test_an_entry_still_holding_the_placeholder(self) -> None:
        self.prepare("python", bump="patch", fill=False)
        self.refused("still says")

    def test_a_release_without_its_entry(self) -> None:
        self.prepare("python", bump="patch")
        changelog = self.root / "python/CHANGELOG.md"
        changelog.write_text(
            re.sub(r"## 1\.2\.1\n\n- Release python\.\n\n", "", changelog.read_text(encoding="utf-8")), encoding="utf-8"
        )
        commit(self.root, "Drop the entry")
        git(self.root, "reset", "-q", "--soft", "HEAD~2")
        commit(self.root, "Release the Python client 1.2.1")
        self.refused(r"python/CHANGELOG.md opens with 1\.2\.0, not with an entry ## 1\.2\.1")

    def edit_versions(self, change: dict[str, str], mnemic_major: int | None = None) -> None:
        path = self.root / "versions.json"
        data = json.loads(path.read_text(encoding="utf-8"))
        data["packages"].update(change)
        if mnemic_major is not None:
            data["mnemicMajor"] = mnemic_major
        path.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")

    def test_a_version_edited_by_hand_without_its_files(self) -> None:
        self.edit_versions({"python": "1.3.0"})
        commit(self.root, "Raise the version")
        self.refused(
            r"python/pyproject.toml: \[project\] version is 1\.2\.0, while versions.json holds python at 1\.3\.0"
        )

    def test_a_version_going_down(self) -> None:
        self.edit_versions({"java": "1.1.0"})
        commit(self.root, "Lower the version")
        self.refused(r"java goes from 1\.2\.0 down to 1\.1\.0")

    def test_a_major_that_is_not_the_mnemic_major(self) -> None:
        self.edit_versions({"java": "2.0.0"})
        (self.root / "java/CHANGELOG.md").write_text("# Changelog\n\n## 2.0.0\n\n- Everything.\n", encoding="utf-8")
        commit(self.root, "Jump the major")
        self.refused(r"java 2\.0\.0 is not of the Mnemic major 1")


class GuideTest(Repository):
    """A Java release is tagged only while the pinned manual's Java guide states the version it releases, and no other,
    wherever a reader copies one: a Gradle or Maven coordinate, the generator's jar or its Maven Central path."""

    def test_a_guide_stating_the_released_version_is_tagged(self) -> None:
        self.prepare("java", version="1.3.0")
        self.assertEqual(self.tags(), ["java-v1.3.0"])

    def test_a_guide_left_at_the_last_version_is_refused_at_every_place_it_states_it(self) -> None:
        self.prepare("java", version="1.3.0", guide=False)
        with self.assertRaises(ReleaseError) as refused:
            self.plan()
        lines = str(refused.exception).splitlines()
        self.assertEqual(len(lines), 5, lines)
        reason = ", not the java 1.3.0 this commit releases: pin a manual whose guide states it"
        for line in lines:
            self.assertRegex(line, r"^spec/Clients/Java/[a-zA-Z]+\.md:\d+ states 1\.2\.0 \(")
            self.assertTrue(line.endswith(reason), line)
        self.assertIn("spec/Clients/Java/README.md:5 states 1.2.0 (a Gradle coordinate)", lines[0])
        self.assertIn("spec/Clients/Java/README.md:13 states 1.2.0 (a Maven version)", lines[1])

    def test_each_place_a_guide_states_a_version_is_read(self) -> None:
        released = java_guide("1.3.0")
        for what, page, stale in (
            ("a Gradle coordinate", "README.md", 'implementation("io.mnemic:mnemic-client:1.3.0-SNAPSHOT")'),
            ("a Maven version", "README.md", "<version>1.2.9</version>"),
            ("a Maven Central path", "codegen.md", "/io/mnemic/mnemic-codegen/1.2.0/"),
            ("the generator's jar", "codegen.md", "java -jar mnemic-codegen-1.2.0-standalone.jar"),
        ):
            with self.subTest(what=what):
                self.tearDown()
                self.setUp()
                self.prepare("java", version="1.3.0")
                path = self.root / "spec/Clients/Java" / page
                fresh = {
                    "a Gradle coordinate": 'implementation("io.mnemic:mnemic-client:1.3.0")',
                    "a Maven version": "<version>1.3.0</version>",
                    "a Maven Central path": "/io/mnemic/mnemic-codegen/1.3.0/",
                    "the generator's jar": "java -jar mnemic-codegen-1.3.0-standalone.jar",
                }[what]
                text = released[f"spec/Clients/Java/{page}"]
                self.assertIn(fresh, text)
                path.write_text(text.replace(fresh, stale), encoding="utf-8")
                git(self.root, "commit", "-q", "-a", "--amend", "--no-edit")
                self.refused(rf"spec/Clients/Java/{page}:\d+ states \S+ \({what}\), not the java 1\.3\.0")

    def test_a_guide_that_states_no_version_is_refused(self) -> None:
        self.prepare("java", version="1.3.0")
        for page in ("README.md", "codegen.md"):
            (self.root / "spec/Clients/Java" / page).write_text("# A page\n\nNo coordinates here.\n", encoding="utf-8")
        git(self.root, "commit", "-q", "-a", "--amend", "--no-edit")
        self.refused(r"spec/Clients/Java/ states no version of the Java client's artifacts")

    def test_a_guide_that_is_not_checked_out_is_refused(self) -> None:
        self.prepare("java", version="1.3.0")
        git(self.root, "rm", "-q", "-r", "spec")
        git(self.root, "commit", "-q", "--amend", "--no-edit")
        self.refused(r"spec/Clients/Java/ does not exist: check out the spec submodule")

    def test_another_package_reads_no_guide(self) -> None:
        git(self.root, "rm", "-q", "-r", "spec")
        commit(self.root, "Leave the manual out")
        self.prepare("python", bump="patch")
        self.assertEqual(self.tags(), ["python-v1.2.1"])

    def test_a_submodule_checked_out_at_another_commit_than_its_pin_is_refused(self) -> None:
        manual = self.root.parent / f"{self.root.name}-manual"
        manual.mkdir()
        self.addCleanup(shutil.rmtree, manual, ignore_errors=True)
        init_repository(manual)
        for path, text in java_guide("1.3.0").items():
            file = manual / path.removeprefix("spec/")
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_text(text, encoding="utf-8", newline="\n")
        pinned = commit(manual, "The manual of 1.3.0")
        for path, text in java_guide("1.2.0").items():
            (manual / path.removeprefix("spec/")).write_text(text, encoding="utf-8", newline="\n")
        commit(manual, "Back to 1.2.0")
        git(self.root, "rm", "-q", "-r", "spec")
        git(self.root, "-c", "protocol.file.allow=always", "submodule", "add", "-q", manual.as_posix(), "spec")
        git(self.root / "spec", "checkout", "-q", pinned)
        git(self.root, "add", "spec")
        commit(self.root, "Pin the manual")
        self.prepare("java", version="1.3.0", guide=False)
        self.assertEqual(self.tags(), ["java-v1.3.0"])
        git(self.root / "spec", "checkout", "-q", "main")
        self.refused(
            rf"spec/ is checked out at [0-9a-f]{{12}}, not at {pinned[:12]}, the commit HEAD pins: run git submodule "
            r"update --init spec"
        )


class MainTest(Repository):
    def test_writes_the_plan_in_release_order(self) -> None:
        self.prepare("typescript-client", "go", bump="patch")
        plan = self.root / "plan.json"
        out = io.StringIO()
        with redirect_stdout(out):
            code = tag_releases.main(["--root", str(self.root), "--base", "HEAD^1", "--plan", str(plan)])
        self.assertEqual(code, 0)
        entries = json.loads(plan.read_text(encoding="utf-8"))
        self.assertEqual(
            [entry["tag"] for entry in entries], ["typescript-client-v1.2.1", "typescript-codegen-v1.2.1", "go/v1.1.1"]
        )
        self.assertEqual(set(entries[0]), {"package", "version", "tag", "title", "notes", "exists"})

    def test_a_refusal_is_an_error_and_no_plan(self) -> None:
        self.prepare("python", bump="patch", fill=False)
        err = io.StringIO()
        with redirect_stderr(err), redirect_stdout(io.StringIO()):
            code = tag_releases.main(
                ["--root", str(self.root), "--base", "HEAD^1", "--plan", str(self.root / "plan.json")]
            )
        self.assertEqual(code, 1)
        self.assertIn("error: python/CHANGELOG.md: the entry for 1.2.1 still says", err.getvalue())
        self.assertFalse((self.root / "plan.json").exists())


if __name__ == "__main__":
    unittest.main()
