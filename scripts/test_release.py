# SPDX-License-Identifier: Apache-2.0
"""The release script against a repository's version files in miniature: every package, the linked moves, the Mnemic
major and every refusal."""

from __future__ import annotations

import io
import json
import tempfile
import tomllib
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from typing import ClassVar

import release
from release import PLACEHOLDER, ReleaseError, Version
from release_fixtures import write_tree


def snapshot(root: Path) -> dict[str, str]:
    return {
        path.relative_to(root).as_posix(): path.read_text(encoding="utf-8")
        for path in root.rglob("*")
        if path.is_file()
    }


class Tree(unittest.TestCase):
    def setUp(self) -> None:
        self._directory = tempfile.TemporaryDirectory()
        self.root = Path(self._directory.name)
        self.versions = write_tree(self.root)

    def tearDown(self) -> None:
        self._directory.cleanup()

    def read(self, path: str) -> str:
        return (self.root / path).read_text(encoding="utf-8")

    def json(self, path: str) -> dict[str, object]:
        data = json.loads(self.read(path))
        assert isinstance(data, dict)
        return data

    def release(self, *names: str, **options: object) -> release.Release:
        result = release.prepare(self.root, names, **options)  # type: ignore[arg-type]
        release.write(self.root, result)
        return result

    def manifest(self) -> dict[str, str]:
        packages = self.json("versions.json")["packages"]
        assert isinstance(packages, dict)
        return packages


class VersionTest(unittest.TestCase):
    def test_parse_and_bump(self) -> None:
        version = Version.parse("1.2.3")
        self.assertEqual(str(version.bump("patch")), "1.2.4")
        self.assertEqual(str(version.bump("minor")), "1.3.0")
        self.assertEqual(str(version.bump("major")), "2.0.0")
        self.assertLess(Version.parse("1.9.9"), Version.parse("1.10.0"))

    def test_refuses_anything_but_major_minor_patch(self) -> None:
        for text in ("1.2", "1.2.3-rc.1", "01.2.3", "v1.2.3", "1.2.3 ", ""):
            with self.subTest(text=text), self.assertRaises(ReleaseError):
                Version.parse(text)


class CheckTest(Tree):
    def test_a_consistent_tree_passes(self) -> None:
        manifest = release.check(self.root)
        self.assertEqual(manifest.mnemic_major, 1)

    def test_every_version_file_that_disagrees_is_named(self) -> None:
        drifts = {
            "typescript/packages/client/package.json": ('"version": "1.2.0"', '"version": "1.2.9"'),
            "typescript/packages/client/jsr.json": ('"version": "1.2.0"', '"version": "1.2.9"'),
            "typescript/package-lock.json": (
                '"name": "@mnemic/client",\n      "version": "1.2.0"',
                '"name": "@mnemic/client",\n      "version": "1.2.9"',
            ),
            "typescript/packages/codegen/package.json": ('"@mnemic/client": "1.2.0"', '"@mnemic/client": "1.2.9"'),
            "typescript/packages/codegen/jsr.json": ("@^1.2.0", "@^1.2.9"),
            "python/pyproject.toml": ('version = "1.2.0"', 'version = "1.2.9"'),
            "python/uv.lock": ('name = "mnemic"\nversion = "1.2.0"', 'name = "mnemic"\nversion = "1.2.9"'),
            "python/src/mnemic/_version.py": ('"1.2.0"', '"1.2.9"'),
            "go/otel/go.mod": ("mnemic.io/go v1.1.0", "mnemic.io/go v1.1.9"),
            "rust/Cargo.toml": ('version = "=1.2.0"', 'version = "=1.2.9"'),
            "rust/mnemic/Cargo.toml": ('version = "1.2.0"\n\n', 'version = "1.2.9"\n\n'),
            "rust/Cargo.lock": ('name = "mnemic-kit"\nversion = "1.2.0"', 'name = "mnemic-kit"\nversion = "1.2.9"'),
            "php/src/Version.php": ("VERSION = '1.2.0'", "VERSION = '1.2.9'"),
        }
        for path, (old, new) in drifts.items():
            with self.subTest(path=path):
                original = self.read(path)
                self.assertIn(old, original)
                (self.root / path).write_text(original.replace(old, new, 1), encoding="utf-8", newline="\n")
                with self.assertRaises(ReleaseError) as raised:
                    release.check(self.root)
                self.assertIn(path, str(raised.exception))
                self.assertIn("9", str(raised.exception))
                (self.root / path).write_text(original, encoding="utf-8", newline="\n")

    def test_a_missing_package_directory_is_refused(self) -> None:
        for path in sorted((self.root / "java").iterdir()):
            path.unlink()
        (self.root / "java").rmdir()
        with self.assertRaisesRegex(ReleaseError, "java/ does not exist"):
            release.check(self.root)

    def test_a_json_file_not_in_json_stringify_form_is_refused(self) -> None:
        path = self.root / "typescript/packages/client/jsr.json"
        path.write_text(json.dumps(json.loads(path.read_text(encoding="utf-8"))) + "\n", encoding="utf-8")
        with self.assertRaisesRegex(ReleaseError, "JSON.stringify"):
            release.check(self.root)

    def test_versions_json_lists_every_package_in_release_order(self) -> None:
        data = self.json("versions.json")
        packages = data["packages"]
        assert isinstance(packages, dict)
        data["packages"] = dict(reversed(list(packages.items())))
        (self.root / "versions.json").write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
        with self.assertRaisesRegex(ReleaseError, "in that order"):
            release.check(self.root)


class PackageReleaseTest(Tree):
    """Each package on its own, by each part of the version."""

    EXPECTED: ClassVar[dict[str, list[tuple[str, str]]]] = {
        "typescript-client": [
            ("typescript/packages/client/package.json", '"version": "{}"'),
            ("typescript/packages/client/jsr.json", '"version": "{}"'),
            ("typescript/packages/codegen/package.json", '"@mnemic/client": "{}"'),
            ("typescript/packages/codegen/jsr.json", '"jsr:@mnemic/client@^{}"'),
        ],
        "typescript-codegen": [
            ("typescript/packages/codegen/package.json", '"version": "{}"'),
            ("typescript/packages/codegen/jsr.json", '"version": "{}"'),
        ],
        "python": [
            ("python/pyproject.toml", 'version = "{}"'),
            ("python/src/mnemic/_version.py", '__version__ = "{}"'),
            ("python/uv.lock", 'name = "mnemic"\nversion = "{}"'),
        ],
        "go": [("go/otel/go.mod", "\tmnemic.io/go v{}\n")],
        "go/otel": [],
        "java": [],
        "rust": [
            ("rust/Cargo.toml", '[workspace.package]\nversion = "{}"'),
            ("rust/Cargo.toml", 'mnemic-protocol = {{ path = "protocol", version = "={}" }}'),
            ("rust/mnemic/Cargo.toml", 'name = "mnemic"\nversion = "{}"'),
            ("rust/mnemic/Cargo.toml", 'mnemic-protocol = {{ path = "../protocol", version = "{}" }}'),
            ("rust/Cargo.lock", 'name = "mnemic-kit"\nversion = "{}"'),
            ("rust/Cargo.lock", 'name = "mnemic-protocol"\nversion = "{}"'),
        ],
        "php": [("php/src/Version.php", "    public const string VERSION = '{}';\n")],
    }

    def test_every_package_by_every_part(self) -> None:
        for key in release.BY_KEY:
            for part in ("minor", "patch"):
                with self.subTest(package=key, bump=part):
                    self.tearDown()
                    self.setUp()
                    before = snapshot(self.root)
                    current = Version.parse(self.versions[key])
                    target = current.bump(part)
                    result = self.release(key, bump=part)
                    self.assertEqual(result.versions[key], target)
                    self.assertEqual(self.manifest()[key], str(target))
                    for path, form in self.EXPECTED[key]:
                        self.assertIn(form.format(target), self.read(path), path)
                    changelog = self.read(release.BY_KEY[key].changelog)
                    self.assertTrue(changelog.startswith(f"# Changelog\n\n## {target}\n\n- "), changelog)
                    self.assertIn(release.check(self.root).versions[key], [target])
                    # Every file the release did not name is byte for byte what it was.
                    after = snapshot(self.root)
                    untouched = set(before) - set(result.files)
                    self.assertEqual(
                        {path: after[path] for path in untouched}, {path: before[path] for path in untouched}
                    )

    def test_rewrites_only_the_version_lines(self) -> None:
        pyproject = self.read("python/pyproject.toml")
        lock = self.read("python/uv.lock")
        cargo_lock = self.read("rust/Cargo.lock")
        self.release("python", "rust", bump="minor")
        self.assertEqual(
            self.read("python/pyproject.toml"), pyproject.replace('version = "1.2.0"', 'version = "1.3.0"')
        )
        self.assertIn('[tool.example]\nversion = "9.9.9"', self.read("python/pyproject.toml"))
        self.assertEqual(
            self.read("python/uv.lock"),
            lock.replace('name = "mnemic"\nversion = "1.2.0"', 'name = "mnemic"\nversion = "1.3.0"'),
        )
        self.assertEqual(self.read("rust/Cargo.lock"), cargo_lock.replace('version = "1.2.0"', 'version = "1.3.0"'))
        self.assertIn('name = "bytes"\nversion = "1.10.1"', self.read("rust/Cargo.lock"))
        self.assertIn('tokio = { version = "1.47", default-features = false }', self.read("rust/Cargo.toml"))
        self.assertEqual(tomllib.loads(self.read("rust/Cargo.toml"))["workspace"]["package"]["version"], "1.3.0")

    def test_a_named_package_gets_a_placeholder_to_fill_in(self) -> None:
        self.release("python", bump="patch")
        self.assertEqual(
            self.read("python/CHANGELOG.md"),
            f"# Changelog\n\n## 1.2.1\n\n- {PLACEHOLDER}\n\n## 1.2.0\n\n- Read rows faster.\n",
        )

    def test_an_exact_version(self) -> None:
        result = self.release("java", version="1.4.0")
        self.assertEqual(result.versions, {"java": Version(1, 4, 0)})
        self.assertEqual(result.title, "Release the Java client 1.4.0")


class LinkedReleaseTest(Tree):
    def test_the_client_releases_the_code_generator_with_its_new_pin(self) -> None:
        result = self.release("typescript-client", bump="minor")
        self.assertEqual(
            result.versions, {"typescript-client": Version(1, 3, 0), "typescript-codegen": Version(1, 2, 1)}
        )
        self.assertEqual(result.title, "Release the TypeScript client 1.3.0 and the TypeScript code generator 1.2.1")
        lock = self.json("typescript/package-lock.json")["packages"]
        assert isinstance(lock, dict)
        self.assertEqual(
            lock["packages/codegen"],
            {"name": "@mnemic/codegen", "version": "1.2.1", "dependencies": {"@mnemic/client": "1.3.0"}},
        )
        self.assertEqual(lock["packages/client"]["version"], "1.3.0")
        self.assertEqual(
            self.json("typescript/packages/codegen/jsr.json")["imports"],
            {"@mnemic/client": "jsr:@mnemic/client@^1.3.0"},
        )
        self.assertIn(
            "- Depends on the TypeScript client 1.3.0.", self.read("typescript/packages/codegen/CHANGELOG.md")
        )
        self.assertNotIn(PLACEHOLDER, self.read("typescript/packages/codegen/CHANGELOG.md"))
        release.check(self.root)

    def test_naming_both_gives_each_its_own_version(self) -> None:
        result = self.release("typescript-client", "typescript-codegen", version="1.5.0")
        self.assertEqual(
            result.versions, {"typescript-client": Version(1, 5, 0), "typescript-codegen": Version(1, 5, 0)}
        )
        self.assertIn(PLACEHOLDER, self.read("typescript/packages/codegen/CHANGELOG.md"))

    def test_the_code_generator_alone_leaves_the_client(self) -> None:
        result = self.release("typescript-codegen", bump="patch")
        self.assertEqual(list(result.versions), ["typescript-codegen"])
        self.assertEqual(
            self.json("typescript/packages/codegen/package.json")["dependencies"], {"@mnemic/client": "1.2.0"}
        )

    def test_the_go_module_moves_the_otel_require_without_releasing_otel(self) -> None:
        result = self.release("go", bump="minor")
        self.assertEqual(result.versions, {"go": Version(1, 2, 0)})
        self.assertIn("\tmnemic.io/go v1.2.0\n", self.read("go/otel/go.mod"))
        self.assertIn("replace mnemic.io/go => ../", self.read("go/otel/go.mod"))
        self.assertEqual(self.manifest()["go/otel"], "1.1.0")
        self.assertFalse((self.root / "go/otel/CHANGELOG.md").exists())
        release.check(self.root)

    def test_releases_are_titled_in_release_order(self) -> None:
        result = self.release("rust", "go/otel", "go", bump="patch")
        self.assertEqual(list(result.versions), ["go", "go/otel", "rust"])
        self.assertEqual(
            result.title, "Release the Go client 1.1.1, the Go OpenTelemetry module 1.1.1 and the Rust client 1.2.1"
        )


class MnemicMajorTest(Tree):
    def test_a_major_bump_is_refused_while_mnemic_keeps_its_major(self) -> None:
        with self.assertRaisesRegex(ReleaseError, "the Mnemic major, 1 \\(pass --mnemic-major"):
            release.prepare(self.root, ["python"], bump="major")

    def test_the_first_release_reaches_the_mnemic_major(self) -> None:
        self.tearDown()
        self._directory = tempfile.TemporaryDirectory()
        self.root = Path(self._directory.name)
        write_tree(self.root, {key: "0.1.0" for key in release.BY_KEY})
        result = self.release("python", "java", bump="major")
        self.assertEqual(result.versions, {"python": Version(1, 0, 0), "java": Version(1, 0, 0)})

    def test_a_new_mnemic_major_moves_the_named_packages(self) -> None:
        result = self.release("typescript-client", "typescript-codegen", version="2.0.0", mnemic_major=2)
        self.assertEqual(set(result.versions.values()), {Version(2, 0, 0)})
        self.assertEqual(self.json("versions.json")["mnemicMajor"], 2)

    def test_a_dependent_moved_into_the_old_major_must_be_named(self) -> None:
        with self.assertRaisesRegex(
            ReleaseError, "typescript-codegen moves with typescript-client .* name typescript-codegen too"
        ):
            release.prepare(self.root, ["typescript-client"], version="2.0.0", mnemic_major=2)

    def test_the_new_mnemic_major_is_above_the_old(self) -> None:
        with self.assertRaisesRegex(ReleaseError, "not above the Mnemic major 1"):
            release.prepare(self.root, ["java"], version="1.3.0", mnemic_major=1)

    def test_a_version_off_the_new_major_is_refused(self) -> None:
        with self.assertRaisesRegex(ReleaseError, "the Mnemic major, 2$"):
            release.prepare(self.root, ["java"], version="3.0.0", mnemic_major=2)


class RefusalTest(Tree):
    def assert_refused(self, pattern: str, names: list[str], **options: object) -> None:
        before = snapshot(self.root)
        with self.assertRaisesRegex(ReleaseError, pattern):
            release.prepare(self.root, names, **options)  # type: ignore[arg-type]
        self.assertEqual(snapshot(self.root), before)

    def test_refusals(self) -> None:
        cases: list[tuple[str, list[str], dict[str, object]]] = [
            ("no package nodejs", ["nodejs"], {"bump": "patch"}),
            ("name each package to release once", ["java", "java"], {"bump": "patch"}),
            ("name each package to release once", [], {"bump": "patch"}),
            ("either --bump or --version", ["java"], {}),
            ("either --bump or --version", ["java"], {"bump": "patch", "version": "1.3.0"}),
            ("is at 1.2.0, so its release is above it, not 1.2.0", ["java"], {"version": "1.2.0"}),
            ("not 1.1.0", ["java"], {"version": "1.1.0"}),
            ("not a version", ["java"], {"version": "1.3"}),
        ]
        for pattern, names, options in cases:
            with self.subTest(pattern=pattern, names=names):
                self.assert_refused(pattern, names, **options)

    def test_an_inconsistent_tree_releases_nothing(self) -> None:
        path = self.root / "python/src/mnemic/_version.py"
        path.write_text(path.read_text(encoding="utf-8").replace("1.2.0", "1.2.5"), encoding="utf-8")
        self.assert_refused("_version.py: __version__ is 1.2.5", ["java"], bump="patch")

    def test_a_changelog_entry_that_exists_already_is_refused(self) -> None:
        path = self.root / "python/CHANGELOG.md"
        path.write_text("# Changelog\n\n## 1.2.1\n\n- Early notes.\n", encoding="utf-8")
        self.assert_refused("already has an entry for 1.2.1", ["python"], bump="patch")

    def test_a_changelog_without_its_heading_is_refused(self) -> None:
        (self.root / "python/CHANGELOG.md").write_text("Changes\n", encoding="utf-8")
        self.assert_refused("does not start with '# Changelog'", ["python"], bump="patch")

    def test_a_lock_entry_without_a_version_of_its_own_is_refused(self) -> None:
        path = self.root / "python/uv.lock"
        text = path.read_text(encoding="utf-8").replace('name = "mnemic"\nversion = "1.2.0"\n', 'name = "mnemic"\n')
        path.write_text(
            text.replace("[package.metadata]\n", '[package.metadata]\nversion = "1.2.0"\n'), encoding="utf-8"
        )
        self.assert_refused(
            r"uv.lock: \[\[package\]\] mnemic: an entry has no version of its own", ["java"], bump="patch"
        )

    def test_a_version_line_the_script_cannot_rewrite_is_refused(self) -> None:
        path = self.root / "python/pyproject.toml"
        path.write_text(
            path.read_text(encoding="utf-8").replace('version = "1.2.0"', "version = '1.2.0'"), encoding="utf-8"
        )
        self.assert_refused("\\[project\\] version is not one line", ["python"], bump="patch")


class MainTest(Tree):
    def run_main(self, *args: str) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            code = release.main(["--root", str(self.root), *args])
        return code, out.getvalue(), err.getvalue()

    def test_check(self) -> None:
        self.assertEqual(self.run_main("--check")[0], 0)
        self.assertEqual(self.run_main("--check", "java")[0], 1)

    def test_release_writes_the_files_and_the_title(self) -> None:
        title = self.root / "title.txt"
        code, out, _ = self.run_main("go/otel", "--bump", "minor", "--title-file", str(title))
        self.assertEqual(code, 0)
        self.assertEqual(title.read_text(encoding="utf-8"), "Release the Go OpenTelemetry module 1.2.0\n")
        self.assertIn("Fill in go/otel/CHANGELOG.md: scripts/check.py and the release refuse it until then.", out)
        self.assertEqual(self.manifest()["go/otel"], "1.2.0")

    def test_a_refusal_writes_nothing_and_says_why(self) -> None:
        before = snapshot(self.root)
        code, _, err = self.run_main("python", "--bump", "major")
        self.assertEqual(code, 1)
        self.assertIn("error: python would be released at 2.0.0", err)
        self.assertEqual(snapshot(self.root), before)


if __name__ == "__main__":
    unittest.main()
