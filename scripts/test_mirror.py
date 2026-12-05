# SPDX-License-Identifier: Apache-2.0
"""The mirror's split, its release plan and the archive check against throwaway repositories: a directory's history,
clones that split alike, merges, signatures, reruns, diverged mirrors and archives that differ from their tree."""

from __future__ import annotations

import io
import json
import shutil
import subprocess
import tempfile
import unittest
import zipfile
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

import mirror
from mirror import MirrorError, Plan, Split
from release_fixtures import commit, git, init_repository

MIRROR_TAG_PREFIX = "php-v"


def write(root: Path, path: str, text: str) -> None:
    file = root / path
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_text(text, encoding="utf-8", newline="\n")


def raw(root: Path, *args: str) -> bytes:
    return subprocess.run(["git", "-c", "core.autocrlf=false", *args], cwd=root, capture_output=True, check=True).stdout


class Repository(unittest.TestCase):
    """A source repository whose php/ directory has a history, and an empty bare mirror beside it."""

    def setUp(self) -> None:
        self._directory = tempfile.TemporaryDirectory()
        self.base = Path(self._directory.name)
        self.root = self.base / "source"
        self.root.mkdir()
        init_repository(self.root)
        write(self.root, "README.md", "# Clients\n")
        self.before = commit(self.root, "Start the repository")
        write(self.root, "php/composer.json", '{"name": "mnemic/client"}\n')
        write(self.root, "php/src/Version.php", "<?php\n")
        self.first = commit(self.root, "Add the PHP client")
        write(self.root, "go/go.mod", "module mnemic.io/go\n")
        self.elsewhere = commit(self.root, "Add the Go client")
        write(self.root, "php/src/Version.php", "<?php\n// 1.0.0\n")
        self.second = commit(self.root, "Release the PHP client 1.0.0")
        self.mirror = self.base / "mirror.git"
        git(self.base, "init", "-q", "--bare", "--initial-branch=main", str(self.mirror))

    def tearDown(self) -> None:
        self._directory.cleanup()

    def split(self, rev: str = "HEAD", root: Path | None = None) -> Split:
        return mirror.split(root or self.root, "php", rev)

    def rev(self, rev: str) -> str:
        return git(self.root, "rev-parse", rev).strip()

    def tag(self, name: str, rev: str = "HEAD") -> None:
        git(self.root, "tag", name, rev)

    def plan(self, tag: str, main: str = "main") -> Plan:
        return mirror.plan(self.root, "php", main, tag, MIRROR_TAG_PREFIX, str(self.mirror))

    def push(self, result: Plan) -> None:
        if result.push:
            git(self.root, "push", "-q", "--atomic", str(self.mirror), *result.push)

    def mirror_ref(self, ref: str) -> str:
        return git(self.mirror, "rev-parse", ref).strip()


class SplitTest(Repository):
    def test_a_mirror_commit_for_every_commit_that_changed_the_directory(self) -> None:
        result = self.split()
        self.assertEqual(len(result.commits), 2)
        first, second = result.commits
        self.assertNotIn(self.before, result.of)
        self.assertEqual(result.of[self.first], first)
        self.assertEqual(result.of[self.elsewhere], first)
        self.assertEqual(result.of[self.second], second)
        self.assertEqual(self.rev(f"{first}^{{tree}}"), self.rev(f"{self.first}:php"))
        self.assertEqual(self.rev(f"{second}^{{tree}}"), self.rev(f"{self.second}:php"))
        self.assertEqual(git(self.root, "rev-list", "--parents", second).split(), [second, first, first])

    def test_a_mirror_commit_keeps_its_sources_author_committer_and_message(self) -> None:
        for source, target in ((self.first, self.split().commits[0]), (self.second, self.split().commits[1])):
            fields = "%an%n%ae%n%aD%n%cn%n%ce%n%cD%n%B"
            self.assertEqual(
                git(self.root, "show", "-s", f"--format={fields}", target),
                git(self.root, "show", "-s", f"--format={fields}", source),
            )

    def test_the_split_is_the_same_in_every_clone_and_every_run(self) -> None:
        clone = self.base / "clone"
        git(self.base, "clone", "-q", "--no-local", str(self.root), str(clone))
        self.assertEqual(self.split().commits, self.split().commits)
        self.assertEqual(self.split("origin/main", clone).commits, self.split().commits)

    def test_merges_count_by_their_first_parent(self) -> None:
        git(self.root, "switch", "-q", "-c", "side")
        write(self.root, "php/src/Side.php", "<?php\n")
        side = commit(self.root, "Work on a side branch")
        git(self.root, "switch", "-q", "main")
        git(self.root, "merge", "-q", "--no-ff", "-m", "Merge the side branch", "side")
        merge = self.rev("HEAD")
        result = self.split()
        self.assertNotIn(side, result.of)
        self.assertEqual(len(result.commits), 3)
        self.assertEqual(self.rev(f"{result.of[merge]}^{{tree}}"), self.rev(f"{merge}:php"))
        self.assertEqual(
            git(self.root, "rev-list", "--parents", "-n", "1", result.of[merge]).split()[1:], [result.commits[1]]
        )

    def test_a_directory_removed_after_it_existed_is_refused(self) -> None:
        git(self.root, "rm", "-q", "-r", "php")
        commit(self.root, "Remove the PHP client")
        with self.assertRaisesRegex(MirrorError, "php/ is gone"):
            self.split()

    def test_a_history_without_the_directory_is_refused(self) -> None:
        with self.assertRaisesRegex(MirrorError, "no commit"):
            self.split(self.before)

    def test_a_directory_that_is_a_file_is_refused(self) -> None:
        with self.assertRaisesRegex(MirrorError, "not a directory"):
            mirror.split(self.root, "README.md", "HEAD")


class MirrorCommitTest(unittest.TestCase):
    """A mirror commit's bytes as a function of its source commit's bytes."""

    AUTHOR = b"author A U Thor <author@example.invalid> 1763700000 +0100"
    COMMITTER = b"committer C O Mitter <committer@example.invalid> 1763700100 -0230"

    def test_signatures_and_merged_tags_are_dropped_and_the_encoding_kept(self) -> None:
        source = b"\n".join(
            [
                b"tree " + b"1" * 40,
                b"parent " + b"2" * 40,
                b"parent " + b"3" * 40,
                self.AUTHOR,
                self.COMMITTER,
                b"encoding ISO-8859-1",
                b"mergetag object " + b"4" * 40,
                b" type commit",
                b"gpgsig -----BEGIN PGP SIGNATURE-----",
                b" ",
                b" abc",
                b" -----END PGP SIGNATURE-----",
                b"",
                b"Caf\xe9 au lait",
                b"",
                b"Body line",
                b"",
            ]
        )
        expected = b"\n".join(
            [
                b"tree " + b"5" * 40,
                b"parent " + b"6" * 40,
                self.AUTHOR,
                self.COMMITTER,
                b"encoding ISO-8859-1",
                b"",
                b"Caf\xe9 au lait",
                b"",
                b"Body line",
                b"",
            ]
        )
        self.assertEqual(mirror.mirror_commit(source, "5" * 40, "6" * 40), expected)

    def test_the_first_mirror_commit_has_no_parent(self) -> None:
        source = b"tree " + b"1" * 40 + b"\n" + self.AUTHOR + b"\n" + self.COMMITTER + b"\n\nStart\n"
        self.assertEqual(
            mirror.mirror_commit(source, "5" * 40, None),
            b"tree " + b"5" * 40 + b"\n" + self.AUTHOR + b"\n" + self.COMMITTER + b"\n\nStart\n",
        )

    def test_a_header_without_a_rule_is_refused(self) -> None:
        source = b"tree " + b"1" * 40 + b"\n" + self.AUTHOR + b"\n" + self.COMMITTER + b"\nnovel x\n\nStart\n"
        with self.assertRaisesRegex(MirrorError, "novel"):
            mirror.mirror_commit(source, "5" * 40, None)

    def test_a_commit_without_one_author_is_refused(self) -> None:
        source = b"tree " + b"1" * 40 + b"\n" + self.COMMITTER + b"\n\nStart\n"
        with self.assertRaisesRegex(MirrorError, "author"):
            mirror.mirror_commit(source, "5" * 40, None)

    def test_a_signed_source_commit_splits_to_an_unsigned_one(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            init_repository(root)
            write(root, "php/a.php", "<?php\n")
            git(root, "add", "-A")
            tree = git(root, "write-tree").strip()
            body = (
                f"tree {tree}\n".encode()
                + self.AUTHOR
                + b"\n"
                + self.COMMITTER
                + b"\ngpgsig -----BEGIN SSH SIGNATURE-----\n abc\n -----END SSH SIGNATURE-----\n\nSigned\n"
            )
            signed = (
                subprocess.run(
                    ["git", "hash-object", "-t", "commit", "-w", "--stdin"],
                    cwd=root,
                    input=body,
                    capture_output=True,
                    check=True,
                )
                .stdout.decode()
                .strip()
            )
            git(root, "update-ref", "refs/heads/main", signed)
            [target] = mirror.split(root, "php", "main").commits
            self.assertNotIn(b"gpgsig", raw(root, "cat-file", "commit", target))
            self.assertEqual(git(root, "show", "-s", "--format=%B", target), "Signed\n\n")


class PlanTest(Repository):
    def test_the_first_release_pushes_main_and_the_tag_and_a_rerun_pushes_nothing(self) -> None:
        self.tag("php-v1.0.0")
        result = self.plan("php-v1.0.0")
        commit_id = self.split().of[self.second]
        self.assertEqual(
            result,
            Plan(
                commit_id,
                self.rev("HEAD:php"),
                "1.0.0",
                None,
                [f"{commit_id}:refs/heads/main", f"{commit_id}:refs/tags/1.0.0"],
            ),
        )
        self.push(result)
        self.assertEqual(self.mirror_ref("refs/heads/main"), commit_id)
        self.assertEqual(self.mirror_ref("refs/tags/1.0.0"), commit_id)
        self.assertEqual(self.mirror_ref("1.0.0^{tree}"), self.rev("php-v1.0.0:php"))
        self.assertEqual(self.plan("php-v1.0.0").push, [])

    def test_the_next_release_moves_main_on(self) -> None:
        self.tag("php-v1.0.0")
        self.push(self.plan("php-v1.0.0"))
        write(self.root, "php/src/Version.php", "<?php\n// 1.1.0\n")
        commit(self.root, "Release the PHP client 1.1.0")
        self.tag("php-v1.1.0")
        result = self.plan("php-v1.1.0")
        self.assertEqual(result.main, self.split().of[self.second])
        self.assertEqual(len(result.push), 2)
        self.push(result)
        self.assertEqual(self.mirror_ref("main^"), self.mirror_ref("1.0.0"))

    def test_an_older_release_never_moves_main_back(self) -> None:
        self.tag("php-v1.0.0", self.first)
        self.tag("php-v1.1.0")
        self.push(self.plan("php-v1.1.0"))
        result = self.plan("php-v1.0.0")
        self.assertEqual(result.push, [f"{self.split().of[self.first]}:refs/tags/1.0.0"])
        self.push(result)
        self.assertEqual(self.plan("php-v1.0.0").push, [])
        self.assertEqual(self.plan("php-v1.1.0").push, [])

    def test_a_release_whose_directory_did_not_change_since_the_last_tags_the_same_commit(self) -> None:
        self.tag("php-v1.0.0", self.first)
        self.tag("php-v1.0.1", self.elsewhere)
        self.push(self.plan("php-v1.0.0"))
        result = self.plan("php-v1.0.1")
        self.assertEqual(result.push, [f"{result.commit}:refs/tags/1.0.1"])
        self.assertEqual(result.commit, self.split().of[self.first])

    def test_a_main_that_is_no_commit_of_the_split_is_refused(self) -> None:
        self.tag("php-v1.0.0")
        foreign = self.base / "foreign"
        foreign.mkdir()
        init_repository(foreign)
        write(foreign, "README.md", "A mirror created with a README\n")
        commit(foreign, "Initial commit")
        git(foreign, "push", "-q", str(self.mirror), "main")
        with self.assertRaisesRegex(MirrorError, "main is .* no commit of the split"):
            self.plan("php-v1.0.0")

    def test_a_mirror_split_from_a_rewritten_history_is_refused(self) -> None:
        self.tag("php-v1.0.0")
        self.push(self.plan("php-v1.0.0"))
        git(self.root, "tag", "-d", "php-v1.0.0")
        git(self.root, "commit", "-q", "--amend", "-m", "Release the PHP client 1.0.0, reworded")
        self.tag("php-v1.0.0")
        with self.assertRaisesRegex(MirrorError, "diverged"):
            self.plan("php-v1.0.0")

    def test_a_mirror_tag_at_another_commit_is_refused(self) -> None:
        self.tag("php-v1.0.0", self.first)
        self.tag("php-v1.1.0")
        self.push(self.plan("php-v1.1.0"))
        git(self.root, "push", "-q", str(self.mirror), f"{self.split().of[self.second]}:refs/tags/1.0.0")
        with self.assertRaisesRegex(MirrorError, "tag 1.0.0 is .* diverged"):
            self.plan("php-v1.1.0")

    def test_a_mirror_tag_that_no_release_made_is_refused(self) -> None:
        self.tag("php-v1.0.0")
        result = self.plan("php-v1.0.0")
        self.push(result)
        git(self.root, "push", "-q", str(self.mirror), f"{result.commit}:refs/tags/9.9.9")
        with self.assertRaisesRegex(MirrorError, "tag 9.9.9 is no release"):
            self.plan("php-v1.0.0")

    def test_any_other_branch_of_the_mirror_is_refused(self) -> None:
        self.tag("php-v1.0.0")
        result = self.plan("php-v1.0.0")
        self.push(result)
        git(self.root, "push", "-q", str(self.mirror), f"{result.commit}:refs/heads/feature")
        with self.assertRaisesRegex(MirrorError, "refs/heads/feature"):
            self.plan("php-v1.0.0")

    def test_a_tag_off_the_first_parent_history_of_main_is_refused(self) -> None:
        git(self.root, "switch", "-q", "-c", "side")
        write(self.root, "php/src/Side.php", "<?php\n")
        commit(self.root, "Work on a side branch")
        self.tag("php-v1.0.0")
        git(self.root, "switch", "-q", "main")
        git(self.root, "merge", "-q", "--no-ff", "-m", "Merge the side branch", "side")
        with self.assertRaisesRegex(MirrorError, "not on the first-parent history"):
            self.plan("php-v1.0.0")

    def test_a_tag_that_names_no_version_is_refused(self) -> None:
        for tag in ("php-v1.0", "php-1.0.0", "python-v1.0.0", "php-v01.0.0"):
            with self.subTest(tag=tag), self.assertRaisesRegex(MirrorError, "not a release tag"):
                self.plan(tag)

    def test_a_mirror_that_does_not_exist_is_refused(self) -> None:
        self.tag("php-v1.0.0")
        shutil.rmtree(self.mirror)
        with self.assertRaisesRegex(MirrorError, "ls-remote"):
            self.plan("php-v1.0.0")


class ArchiveTest(Repository):
    ATTRIBUTES = "/* export-ignore\n/composer.json -export-ignore\n/src -export-ignore\n/bin -export-ignore\n"

    def setUp(self) -> None:
        super().setUp()
        write(self.root, "php/.gitattributes", self.ATTRIBUTES)
        write(self.root, "php/tests/VersionTest.php", "<?php\n")
        write(self.root, "php/bin/tool", "#!/usr/bin/env php\n<?php\n")
        commit(self.root, "Ship the code alone")
        # The mode goes on disk as well as into the index: where git reads file modes (core.fileMode, Linux's
        # default), commit()'s `add -A` stages the file's mode from disk again and would drop the index's bit.
        (self.root / "php/bin/tool").chmod(0o755)
        git(self.root, "update-index", "--chmod=+x", "php/bin/tool")
        commit(self.root, "Make the tool executable")
        self.commit = self.split().commits[-1]
        self.archive = self.base / "archive.zip"

    def git_archive(self, source: str) -> Path:
        prefix = f"mnemic-client-php-{source[:7]}/" if ":" not in source else "php/"
        git(self.root, "archive", "--format=zip", f"--prefix={prefix}", "-o", str(self.archive), source)
        return self.archive

    def rewrite(
        self, change: dict[str, bytes | None], comment: bytes | None = None, executable: frozenset[str] = frozenset()
    ) -> Path:
        """The archive git wrote, with files replaced, removed (None) or added, or its comment or modes changed."""
        original = zipfile.ZipFile(self.git_archive(self.commit))
        top = original.infolist()[0].filename.split("/", 1)[0]
        target = self.base / "changed.zip"
        with zipfile.ZipFile(target, "w") as changed:
            changed.comment = original.comment if comment is None else comment
            names: set[str] = set()
            for info in original.infolist():
                path = info.filename.split("/", 1)[1]
                names.add(path)
                if path in change and change[path] is None:
                    continue
                if path in executable:
                    info.external_attr = 0o100755 << 16
                changed.writestr(info, change.get(path) or original.read(info))
            for path, content in change.items():
                if path not in names and content is not None:
                    changed.writestr(f"{top}/{path}", content)
        return target

    def check(self, archive: Path, source: str | None = None) -> list[str]:
        return mirror.check_archive(self.root, archive, source or self.commit)

    def test_the_archive_of_a_mirror_commit_holds_what_export_ignore_keeps(self) -> None:
        left_out = self.check(self.git_archive(self.commit))
        self.assertEqual(left_out, [".gitattributes", "tests/VersionTest.php"])

    def test_the_archive_of_a_tree_has_no_comment(self) -> None:
        self.assertEqual(
            self.check(self.git_archive("HEAD:php"), "HEAD:php"), [".gitattributes", "tests/VersionTest.php"]
        )
        with self.assertRaisesRegex(MirrorError, "comment"):
            self.check(self.git_archive(self.commit), "HEAD:php")

    def test_an_archive_of_another_commit_is_refused(self) -> None:
        with self.assertRaisesRegex(MirrorError, "comment"):
            self.check(self.git_archive(self.split().commits[0]))

    def test_a_changed_missing_or_extra_file_is_refused(self) -> None:
        cases: dict[str, dict[str, bytes | None]] = {
            "differs": {"src/Version.php": b"<?php\n// changed\n"},
            "lacks composer.json": {"composer.json": None},
            "holds tests/VersionTest.php": {"tests/VersionTest.php": b"<?php\n"},
        }
        for message, change in cases.items():
            with self.subTest(message=message), self.assertRaisesRegex(MirrorError, message):
                self.check(self.rewrite(change))

    def test_an_executable_bit_the_tree_does_not_have_is_refused(self) -> None:
        with self.assertRaisesRegex(MirrorError, "src/Version.php is executable"):
            self.check(self.rewrite({}, executable=frozenset({"src/Version.php"})))

    def test_a_lost_executable_bit_is_refused(self) -> None:
        original = zipfile.ZipFile(self.git_archive(self.commit))
        target = self.base / "plain.zip"
        with zipfile.ZipFile(target, "w") as changed:
            changed.comment = original.comment
            for info in original.infolist():
                info.external_attr = 0
                changed.writestr(info, original.read(info))
        with self.assertRaisesRegex(MirrorError, "bin/tool is not executable"):
            self.check(target)

    def test_the_php_trees_own_attributes_keep_its_text_as_committed_under_any_line_ending_setting(self) -> None:
        # git archive HEAD:php reads the attributes of that tree alone, never the repository root's eol=lf, so
        # php/'s own .gitattributes keeps a text file's committed LF where Git for Windows' core.autocrlf=true would
        # write CRLF.
        attributes = (Path(__file__).resolve().parent.parent / "php" / ".gitattributes").read_text(encoding="utf-8")
        write(self.root, "php/.gitattributes", attributes)
        write(self.root, "php/README.md", "# mnemic/client\n")
        write(self.root, "php/LICENSE", "Apache-2.0\n")
        write(self.root, "php/NOTICE", "Mnemic\n")
        commit(self.root, "Ship the PHP tree's own attributes")
        for setting in ("true", "input", "false"):
            with self.subTest(autocrlf=setting):
                subprocess.run(
                    [
                        "git",
                        "-c",
                        f"core.autocrlf={setting}",
                        "archive",
                        "--format=zip",
                        "--prefix=php/",
                        "-o",
                        str(self.archive),
                        "HEAD:php",
                    ],
                    cwd=self.root,
                    check=True,
                    capture_output=True,
                )
                self.check(self.archive, "HEAD:php")

    def test_a_wrong_comment_is_refused(self) -> None:
        with self.assertRaisesRegex(MirrorError, "comment"):
            self.check(self.rewrite({}, comment=b"0" * 40))

    def test_an_archive_without_one_top_level_directory_is_refused(self) -> None:
        target = self.base / "flat.zip"
        git(self.root, "archive", "--format=zip", "-o", str(target), self.commit)
        with self.assertRaisesRegex(MirrorError, "not one directory"):
            self.check(target)

    def test_a_tree_with_a_symbolic_link_is_refused(self) -> None:
        blob = (
            subprocess.run(
                ["git", "hash-object", "-w", "--stdin"],
                cwd=self.root,
                input=b"composer.json",
                capture_output=True,
                check=True,
            )
            .stdout.decode()
            .strip()
        )
        git(self.root, "update-index", "--add", "--cacheinfo", f"120000,{blob},php/link")
        tree = git(self.root, "write-tree").strip()
        with self.assertRaisesRegex(MirrorError, "mode 120000"):
            self.check(self.archive, f"{tree}:php")


class CommandTest(Repository):
    def run_main(self, *args: str) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            code = mirror.main(["--root", str(self.root), *args])
        return code, out.getvalue(), err.getvalue()

    def test_split_prints_the_mirror_commit_of_the_revision(self) -> None:
        code, out, _ = self.run_main("split", "--prefix", "php", "--rev", self.elsewhere)
        self.assertEqual((code, out), (0, f"{self.split().of[self.first]}\n"))
        code, _, err = self.run_main("split", "--prefix", "php", "--rev", self.before)
        self.assertEqual(code, 1)
        self.assertIn("error:", err)

    def test_plan_writes_its_json(self) -> None:
        self.tag("php-v1.0.0")
        output = self.base / "plan.json"
        args = ["plan", "--prefix", "php", "--main", "main", "--tag", "php-v1.0.0", "--tag-prefix", "php-v"]
        code, out, _ = self.run_main(*args, "--mirror", str(self.mirror), "--output", str(output))
        self.assertEqual(code, 0)
        data = json.loads(output.read_text(encoding="utf-8"))
        self.assertEqual(data["tag"], "1.0.0")
        self.assertEqual(data["push"], self.plan("php-v1.0.0").push)
        self.assertIn(data["commit"], out)

    def test_a_path_the_console_cannot_encode_is_printed_escaped(self) -> None:
        write(self.root, "php/.gitattributes", "/tests export-ignore\n")
        write(self.root, "php/tests/Kĸ.php", "<?php\n")
        commit(self.root, "Name a test file beyond the console's code page")
        source = self.split().commits[-1]
        archive = self.base / "archive.zip"
        git(self.root, "archive", "--format=zip", "--prefix=x/", "-o", str(archive), source)
        out = io.TextIOWrapper(io.BytesIO(), encoding="cp1252", errors="strict")
        with redirect_stdout(out):
            code = mirror.main(["--root", str(self.root), "check-archive", str(archive), "--source", source])
        out.flush()
        self.assertEqual(code, 0)
        self.assertIn(b"Left out by export-ignore: tests/K\\u0138.php", out.buffer.getvalue())

    def test_a_refused_archive_names_each_failure(self) -> None:
        archive = self.base / "archive.zip"
        git(self.root, "archive", "--format=zip", "--prefix=x/", "-o", str(archive), self.first)
        code, _, err = self.run_main("check-archive", str(archive), "--source", self.split().commits[-1])
        self.assertEqual(code, 1)
        self.assertGreaterEqual(err.count("error:"), 2)


if __name__ == "__main__":
    unittest.main()
