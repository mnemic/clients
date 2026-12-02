# SPDX-License-Identifier: Apache-2.0
"""Prepares the release of packages of this repository, and checks that every version file agrees with versions.json.

`release.py PACKAGE... (--bump major|minor|patch | --version X.Y.Z) [--mnemic-major N]` gives each named package its
next version in versions.json and in every file that declares it, moves the packages that must move with it (the code
generator's pin of the client, which releases the code generator too, and the OpenTelemetry module's require of the go
module), and puts a changelog entry for each released package at the top of its CHANGELOG.md for the author to fill in.
It refuses a version whose major is not the Mnemic major in versions.json, unless --mnemic-major says Mnemic's major
changed. It prints the release's title, which names every package and version it releases and is the headline of the
release's commit and pull request (--title-file writes it to a file too). `release.py --check` refuses a tree whose
version files disagree with versions.json. Nothing is written unless every file of the release can be.

The script needs only the Python standard library (3.11 or later), so it runs on the maintainer's machine, in CI and in
the release tooling's container alike.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
import tomllib
from collections.abc import Callable, Iterable, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

VERSIONS_FILE = "versions.json"
CHANGELOG = "CHANGELOG.md"
CHANGELOG_HEADER = "# Changelog\n"
# The line a new entry starts with, which the author replaces; the release plan (tag_releases.py), which the release
# pull request's check and the release tooling run, refuses an entry that still holds it.
PLACEHOLDER = "Describe what this release changes for the people who use the package."

_VERSION = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
BUMPS = ("major", "minor", "patch")


class ReleaseError(Exception):
    """A release, or a check, that the tree refuses; the message says what to change."""


@dataclass(frozen=True, order=True)
class Version:
    """A version MAJOR.MINOR.PATCH, without a pre-release or build part."""

    major: int
    minor: int
    patch: int

    @classmethod
    def parse(cls, text: str) -> Version:
        match = _VERSION.fullmatch(text)
        if match is None:
            raise ReleaseError(f"{text!r} is not a version MAJOR.MINOR.PATCH")
        return cls(int(match[1]), int(match[2]), int(match[3]))

    def bump(self, part: str) -> Version:
        if part == "major":
            return Version(self.major + 1, 0, 0)
        if part == "minor":
            return Version(self.major, self.minor + 1, 0)
        if part == "patch":
            return Version(self.major, self.minor, self.patch + 1)
        raise ReleaseError(f"{part!r} is not one of {', '.join(BUMPS)}")

    def __str__(self) -> str:
        return f"{self.major}.{self.minor}.{self.patch}"


# --- Version fields: where a file declares a version, read and rewritten as text -------------------------------------


class Field:
    """One place in one file that holds a version, read and rewritten without touching the rest of the file."""

    path: str

    def describe(self) -> str:
        raise NotImplementedError

    def read(self, text: str) -> list[str]:
        """The versions this place holds, as MAJOR.MINOR.PATCH text; a place may hold several (lock entries)."""
        raise NotImplementedError

    def rewrite(self, text: str, version: Version) -> str:
        raise NotImplementedError


def _json_dump(data: Any) -> str:
    """The text JSON.stringify(data, null, 2) writes, with a final line end, as npm and Prettier write these files."""
    return json.dumps(data, indent=2, ensure_ascii=False) + "\n"


def _json_load(path: str, text: str) -> Any:
    data = json.loads(text)
    if _json_dump(data) != text:
        raise ReleaseError(f"{path} is not in the form JSON.stringify writes, which the release rewrites it in")
    return data


def _strip_prefix(path: str, where: str, value: object, prefix: str) -> str:
    if not isinstance(value, str) or not value.startswith(prefix):
        raise ReleaseError(f"{path}: {where} is {value!r}, not {prefix}<version>")
    return value[len(prefix) :]


@dataclass(frozen=True)
class JsonField(Field):
    """A string in a JSON file at a path of keys, holding a version after a fixed prefix."""

    path: str
    keys: tuple[str, ...]
    prefix: str = ""

    def describe(self) -> str:
        return f"{self.path}: {' > '.join(self.keys)}"

    def _parent(self, data: Any) -> dict[str, Any]:
        node = data
        for key in self.keys[:-1]:
            if not isinstance(node, dict) or key not in node:
                raise ReleaseError(f"{self.describe()} does not exist")
            node = node[key]
        if not isinstance(node, dict) or self.keys[-1] not in node:
            raise ReleaseError(f"{self.describe()} does not exist")
        return node

    def read(self, text: str) -> list[str]:
        value = self._parent(_json_load(self.path, text))[self.keys[-1]]
        return [_strip_prefix(self.path, " > ".join(self.keys), value, self.prefix)]

    def rewrite(self, text: str, version: Version) -> str:
        data = _json_load(self.path, text)
        self._parent(data)[self.keys[-1]] = f"{self.prefix}{version}"
        return _json_dump(data)


_TABLE_HEADER = re.compile(r"^\s*\[")
_TOML_STRING_KEY = r'^(\s*{key}\s*=\s*")([^"]*)(")'


def _toml_parse(path: str, text: str) -> dict[str, Any]:
    try:
        return tomllib.loads(text)
    except tomllib.TOMLDecodeError as error:
        raise ReleaseError(f"{path} is not TOML: {error}") from error


def _table_lines(lines: list[str], header: str) -> range:
    """The indices of the lines of a [table] up to the next header."""
    for index, line in enumerate(lines):
        if line.strip() == header:
            end = index + 1
            while end < len(lines) and not _TABLE_HEADER.match(lines[end]):
                end += 1
            return range(index + 1, end)
    raise ReleaseError(f"has no {header} table")


@dataclass(frozen=True)
class TomlField(Field):
    """A string key of a TOML table, `version = "1.2.3"` under `[project]` or `[workspace.package]`."""

    path: str
    table: tuple[str, ...]
    key: str = "version"

    def describe(self) -> str:
        return f"{self.path}: [{'.'.join(self.table)}] {self.key}"

    def read(self, text: str) -> list[str]:
        node: Any = _toml_parse(self.path, text)
        for part in (*self.table, self.key):
            if not isinstance(node, dict) or part not in node:
                raise ReleaseError(f"{self.describe()} does not exist")
            node = node[part]
        if not isinstance(node, str):
            raise ReleaseError(f"{self.describe()} is not a string")
        return [node]

    def rewrite(self, text: str, version: Version) -> str:
        lines = text.splitlines(keepends=True)
        pattern = re.compile(_TOML_STRING_KEY.format(key=re.escape(self.key)))
        try:
            rows = _table_lines(lines, f"[{'.'.join(self.table)}]")
        except ReleaseError as error:
            raise ReleaseError(f"{self.path} {error}") from error
        hits = [index for index in rows if pattern.match(lines[index])]
        if len(hits) != 1:
            raise ReleaseError(f'{self.describe()} is not one line `{self.key} = "..."` the release can rewrite')
        lines[hits[0]] = pattern.sub(lambda m: f"{m[1]}{version}{m[3]}", lines[hits[0]], count=1)
        return "".join(lines)


@dataclass(frozen=True)
class TomlArrayField(Field):
    """The version of the [[package]] entries of a lock file (uv.lock, Cargo.lock) that a predicate selects."""

    path: str
    select: Callable[[dict[str, Any]], bool]
    what: str

    def describe(self) -> str:
        return f"{self.path}: [[package]] {self.what}"

    def _selected(self, text: str) -> list[int]:
        packages = _toml_parse(self.path, text).get("package", [])
        selected = [index for index, entry in enumerate(packages) if self.select(entry)]
        if not selected:
            raise ReleaseError(f"{self.describe()} has no entry")
        return selected

    def read(self, text: str) -> list[str]:
        packages = _toml_parse(self.path, text)["package"]
        versions = [packages[index].get("version") for index in self._selected(text)]
        if not all(isinstance(version, str) for version in versions):
            raise ReleaseError(f"{self.describe()}: an entry has no version of its own")
        return [str(version) for version in versions]

    def rewrite(self, text: str, version: Version) -> str:
        selected = set(self._selected(text))
        lines = text.splitlines(keepends=True)
        pattern = re.compile(_TOML_STRING_KEY.format(key="version"))
        entry = -1
        # Only an entry's own keys, before the first of its sub-tables ([package.metadata] and the like), are its own.
        own = False
        done: set[int] = set()
        for index, line in enumerate(lines):
            if line.strip() == "[[package]]":
                entry += 1
                own = True
            elif _TABLE_HEADER.match(line):
                own = False
            elif own and entry in selected and entry not in done and pattern.match(line):
                lines[index] = pattern.sub(lambda m: f"{m[1]}{version}{m[3]}", line, count=1)
                done.add(entry)
        if done != selected:
            raise ReleaseError(f"{self.describe()}: an entry's version is not a line the release can rewrite")
        return "".join(lines)


@dataclass(frozen=True)
class LineField(Field):
    """The one line of a file that a pattern matches, whose group `version` holds the version after a prefix."""

    path: str
    pattern: str
    what: str

    def describe(self) -> str:
        return f"{self.path}: {self.what}"

    def _match(self, text: str) -> re.Match[str]:
        matches = list(re.finditer(self.pattern, text, flags=re.MULTILINE))
        if len(matches) != 1:
            raise ReleaseError(f"{self.describe()} is not one line the release can rewrite")
        return matches[0]

    def read(self, text: str) -> list[str]:
        return [self._match(text)["version"]]

    def rewrite(self, text: str, version: Version) -> str:
        match = self._match(text)
        return text[: match.start("version")] + str(version) + text[match.end("version") :]


@dataclass(frozen=True)
class CargoPin(Field):
    """A path dependency of a Cargo manifest on a crate of the same workspace, whose version requirement names the
    workspace's version after its operator (`=1.2.3`), on one line `name = { path = "...", version = "=1.2.3" }`."""

    path: str
    table: tuple[str, ...]
    name: str

    def describe(self) -> str:
        return f"{self.path}: [{'.'.join(self.table)}] {self.name}"

    def _requirement(self, text: str) -> str:
        node: Any = _toml_parse(self.path, text)
        for part in (*self.table, self.name, "version"):
            node = node[part]
        return str(node)

    def read(self, text: str) -> list[str]:
        return [self._requirement(text).lstrip("=^~ ")]

    def rewrite(self, text: str, version: Version) -> str:
        lines = text.splitlines(keepends=True)
        line = re.compile(rf'^(\s*"?{re.escape(self.name)}"?\s*=\s*\{{.*\bversion\s*=\s*")([=^~ ]*)([^"]*)(")')
        try:
            rows = _table_lines(lines, f"[{'.'.join(self.table)}]")
        except ReleaseError as error:
            raise ReleaseError(f"{self.path} {error}") from error
        hits = [index for index in rows if line.match(lines[index])]
        if len(hits) != 1:
            raise ReleaseError(f"{self.describe()} is not one inline-table line the release can rewrite")
        lines[hits[0]] = line.sub(lambda m: f"{m[1]}{m[2]}{version}{m[4]}", lines[hits[0]], count=1)
        return "".join(lines)


# --- The packages --------------------------------------------------------------------------------------------------


@dataclass(frozen=True)
class Guide:
    """The pinned manual's guide to a package, a folder of the spec submodule, whose pages state the version a reader
    installs: each form is what a reader copies (a coordinate, a file name) and the pattern whose group `version` holds
    it. The release script never writes it, since it is the manual's; the release plan (tag_releases.py) refuses the
    package's release unless the pin's guide states the version it releases and no other."""

    folder: str
    forms: tuple[tuple[str, str], ...]

    def statements(self, root: Path) -> list[tuple[str, int, str, str]]:
        """Every version the guide's pages state, in page and then text order: the page, its line, the form and the
        version as written."""
        folder = root / self.folder
        if not folder.is_dir():
            raise ReleaseError(f"{self.folder}/ does not exist: check out the spec submodule with git submodule update")
        found: list[tuple[str, int, str, str]] = []
        for page in sorted(folder.glob("*.md"), key=lambda each: each.name):
            text = page.read_text(encoding="utf-8")
            hits = sorted(
                (match.start("version"), what, match["version"])
                for what, pattern in self.forms
                for match in re.finditer(pattern, text)
            )
            for start, what, version in hits:
                found.append((f"{self.folder}/{page.name}", text.count("\n", 0, start) + 1, what, version))
        return found


# Where the Java guide states the version: a Gradle coordinate (`io.mnemic:mnemic-client:1.2.3`, a classifier after it),
# a Maven dependency's version, a path of Maven Central's (`/io/mnemic/mnemic-codegen/1.2.3/`) and the code generator's
# standalone jar. A version is read up to the character that ends it there, so a pre-release (`1.2.3-SNAPSHOT`) is read
# whole and refused.
JAVA_GUIDE = Guide(
    "spec/Clients/Java",
    (
        ("a Gradle coordinate", r"\bio\.mnemic:mnemic-[a-z-]+:(?P<version>[^\s\"':)]+)"),
        (
            "a Maven version",
            r"<groupId>io\.mnemic</groupId>\s*<artifactId>mnemic-[a-z-]+</artifactId>\s*"
            r"<version>(?P<version>[^<]*)</version>",
        ),
        ("a Maven Central path", r"/io/mnemic/mnemic-[a-z-]+/(?P<version>[^/\s]+)/"),
        ("the generator's jar", r"\bmnemic-codegen-(?P<version>[0-9][^\s/\"']*?)-standalone\.jar\b"),
    ),
)


@dataclass(frozen=True)
class Package:
    """A package released by its own tag: its key in versions.json, the files that declare its version, its tag, and
    the guide of the pinned manual that states its version, if one does."""

    key: str
    title: str
    directory: str
    tag_prefix: str
    fields: Callable[[Path], list[Field]] = field(default=lambda root: [])
    guide: Guide | None = None

    def tag(self, version: Version) -> str:
        return f"{self.tag_prefix}{version}"

    @property
    def changelog(self) -> str:
        return f"{self.directory}/{CHANGELOG}"


@dataclass(frozen=True)
class Link:
    """Where a package (the dependent) names the version of another (the dependency). The dependent's files follow
    every release of the dependency; `releases_dependent` releases the dependent with it, as an exact npm pin needs."""

    dependent: str
    dependency: str
    fields: Callable[[Path], list[Field]]
    releases_dependent: bool


def _rust_fields(root: Path) -> list[Field]:
    """The Rust workspace's version: [workspace.package], every literal member version, every pin of one member on
    another (keeping its operator), and the members' entries in Cargo.lock."""
    manifest_path = "rust/Cargo.toml"
    manifest = _toml_parse(manifest_path, _read(root, manifest_path))
    members: list[str] = []
    for pattern in manifest.get("workspace", {}).get("members", []):
        found = sorted(path.parent for path in (root / "rust").glob(f"{pattern}/Cargo.toml"))
        if not found:
            raise ReleaseError(f"rust/Cargo.toml names the member {pattern!r}, which has no Cargo.toml")
        members.extend(path.relative_to(root).as_posix() for path in found)
    names: dict[str, str] = {}
    for member in members:
        names[_toml_parse(member, _read(root, f"{member}/Cargo.toml"))["package"]["name"]] = member
    fields: list[Field] = [TomlField(manifest_path, ("workspace", "package"))]
    for path in [manifest_path, *(f"{member}/Cargo.toml" for member in members)]:
        data = _toml_parse(path, _read(root, path))
        if path != manifest_path and isinstance(data.get("package", {}).get("version"), str):
            fields.append(TomlField(path, ("package",)))
        tables: list[tuple[str, ...]] = [("workspace", "dependencies")] if path == manifest_path else []
        tables += [("dependencies",), ("dev-dependencies",), ("build-dependencies",)]
        for table in tables:
            node: Any = data
            for part in table:
                node = node.get(part, {}) if isinstance(node, dict) else {}
            for name, spec in node.items():
                crate = spec.get("package", name) if isinstance(spec, dict) else name
                if crate in names and isinstance(spec, dict) and "path" in spec and "version" in spec:
                    fields.append(CargoPin(path, table, name))
    if (root / "rust/Cargo.lock").exists():
        local = set(names)
        fields.append(
            TomlArrayField(
                "rust/Cargo.lock",
                lambda entry: entry.get("name") in local and "source" not in entry,
                "of the workspace's crates",
            )
        )
    return fields


PACKAGES: tuple[Package, ...] = (
    # In release order: a package comes after every package it names a version of.
    Package(
        "typescript-client",
        "the TypeScript client",
        "typescript/packages/client",
        "typescript-client-v",
        lambda root: [
            JsonField("typescript/packages/client/package.json", ("version",)),
            JsonField("typescript/packages/client/jsr.json", ("version",)),
            JsonField("typescript/package-lock.json", ("packages", "packages/client", "version")),
        ],
    ),
    Package(
        "typescript-codegen",
        "the TypeScript code generator",
        "typescript/packages/codegen",
        "typescript-codegen-v",
        lambda root: [
            JsonField("typescript/packages/codegen/package.json", ("version",)),
            JsonField("typescript/packages/codegen/jsr.json", ("version",)),
            JsonField("typescript/package-lock.json", ("packages", "packages/codegen", "version")),
        ],
    ),
    Package(
        "python",
        "the Python client",
        "python",
        "python-v",
        lambda root: [
            TomlField("python/pyproject.toml", ("project",)),
            TomlArrayField("python/uv.lock", lambda entry: entry.get("name") == "mnemic", "mnemic"),
            LineField("python/src/mnemic/_version.py", r'^__version__ = "(?P<version>[^"]*)"', "__version__"),
        ],
    ),
    # A Go module's version is its tag alone: no file of the module holds it.
    Package("go", "the Go client", "go", "go/v"),
    Package("go/otel", "the Go OpenTelemetry module", "go/otel", "go/otel/v"),
    # The Java build takes its version from the tag, as the releaseVersion property, so versions.json alone holds it;
    # the pinned manual's Java guide states it to readers.
    Package("java", "the Java client", "java", "java-v", guide=JAVA_GUIDE),
    Package("rust", "the Rust client", "rust", "rust-v", _rust_fields),
    # Composer reads a package's version from its tag, so composer.json holds none; the client's constant does.
    Package(
        "php",
        "the PHP client",
        "php",
        "php-v",
        lambda root: [
            LineField(
                "php/src/Version.php",
                r"^    public const string VERSION = '(?P<version>[^']*)';$",
                "Version::VERSION",
            )
        ],
    ),
)

LINKS: tuple[Link, ...] = (
    Link(
        "typescript-codegen",
        "typescript-client",
        lambda root: [
            JsonField("typescript/packages/codegen/package.json", ("dependencies", "@mnemic/client")),
            JsonField("typescript/packages/codegen/jsr.json", ("imports", "@mnemic/client"), "jsr:@mnemic/client@^"),
            JsonField(
                "typescript/package-lock.json", ("packages", "packages/codegen", "dependencies", "@mnemic/client")
            ),
        ],
        releases_dependent=True,
    ),
    Link(
        "go/otel",
        "go",
        lambda root: [
            LineField(
                "go/otel/go.mod",
                r"^(?:require[ \t]+|[ \t]+)mnemic\.io/go[ \t]+v(?P<version>[^\s/]+)[ \t]*(?://.*)?$",
                "require mnemic.io/go",
            )
        ],
        # Go's minimal version selection gives a program the newest mnemic.io/go any module requires, so the
        # OpenTelemetry module needs no release of its own when the go module moves.
        releases_dependent=False,
    ),
)

BY_KEY = {package.key: package for package in PACKAGES}


# --- versions.json -------------------------------------------------------------------------------------------------


@dataclass
class Manifest:
    """versions.json: the Mnemic major every package's major is, and the version of every package at this commit."""

    mnemic_major: int
    versions: dict[str, Version]

    @classmethod
    def parse(cls, text: str, where: str = VERSIONS_FILE) -> Manifest:
        data = _json_load(where, text)
        if not isinstance(data, dict) or set(data) != {"mnemicMajor", "packages"}:
            raise ReleaseError(f"{where} holds exactly mnemicMajor and packages")
        major = data["mnemicMajor"]
        if not isinstance(major, int) or isinstance(major, bool) or major < 1:
            raise ReleaseError(f"{where}: mnemicMajor is {major!r}, not a whole number from 1")
        packages = data["packages"]
        if not isinstance(packages, dict) or list(packages) != [package.key for package in PACKAGES]:
            raise ReleaseError(f"{where}: packages names {', '.join(BY_KEY)}, in that order")
        return cls(major, {key: Version.parse(value) for key, value in packages.items()})

    def dump(self) -> str:
        return _json_dump(
            {"mnemicMajor": self.mnemic_major, "packages": {key: str(value) for key, value in self.versions.items()}}
        )


def _read(root: Path, path: str) -> str:
    file = root / path
    if not file.is_file():
        raise ReleaseError(f"{path} does not exist")
    return file.read_text(encoding="utf-8")


def load_manifest(root: Path) -> Manifest:
    return Manifest.parse(_read(root, VERSIONS_FILE))


# --- The check -----------------------------------------------------------------------------------------------------


def check(root: Path) -> Manifest:
    """Refuses a tree in which a version file disagrees with versions.json, or a package names a version of another
    that versions.json does not hold for it; returns the manifest."""
    manifest = load_manifest(root)
    failures: list[str] = []

    def expect(fields: Iterable[Field], version: Version, whose: str) -> None:
        for place in fields:
            try:
                found = place.read(_read(root, place.path))
            except ReleaseError as error:
                failures.append(str(error))
                continue
            for value in found:
                if value != str(version):
                    failures.append(f"{place.describe()} is {value}, while versions.json holds {whose} at {version}")

    for package in PACKAGES:
        if not (root / package.directory).is_dir():
            failures.append(f"{package.directory}/ does not exist, while versions.json lists {package.key}")
            continue
        try:
            expect(package.fields(root), manifest.versions[package.key], package.key)
        except ReleaseError as error:
            failures.append(str(error))
    for link in LINKS:
        expect(link.fields(root), manifest.versions[link.dependency], link.dependency)
    if failures:
        raise ReleaseError("\n".join(failures))
    return manifest


# --- The release ---------------------------------------------------------------------------------------------------


@dataclass
class Release:
    """What a release changes: every released package's new version, the files' new texts and the commit's title."""

    versions: dict[str, Version]
    files: dict[str, str]
    title: str


def _entry(version: Version, lines: Sequence[str]) -> str:
    return f"## {version}\n\n" + "".join(f"- {line}\n" for line in lines) + "\n"


def _with_entry(path: str, text: str | None, version: Version, lines: Sequence[str]) -> str:
    if text is None:
        return f"{CHANGELOG_HEADER}\n{_entry(version, lines)}".rstrip("\n") + "\n"
    if not text.startswith(CHANGELOG_HEADER):
        raise ReleaseError(f"{path} does not start with {CHANGELOG_HEADER.strip()!r}")
    if re.search(rf"^## {re.escape(str(version))}\s*$", text, flags=re.MULTILINE):
        raise ReleaseError(f"{path} already has an entry for {version}")
    rest = text[len(CHANGELOG_HEADER) :].lstrip("\n")
    return f"{CHANGELOG_HEADER}\n{_entry(version, lines)}{rest}".rstrip("\n") + "\n"


def _title(versions: dict[str, Version]) -> str:
    parts = [f"{BY_KEY[key].title} {version}" for key, version in versions.items()]
    listed = parts[0] if len(parts) == 1 else ", ".join(parts[:-1]) + " and " + parts[-1]
    return "Release " + listed


def prepare(
    root: Path,
    names: Sequence[str],
    *,
    bump: str | None = None,
    version: str | None = None,
    mnemic_major: int | None = None,
) -> Release:
    """Works out a release of the named packages and of the packages that must move with them, refusing anything
    the rules refuse, without writing a file."""
    if (bump is None) == (version is None):
        raise ReleaseError("name either --bump or --version")
    unknown = [name for name in names if name not in BY_KEY]
    if unknown:
        raise ReleaseError(f"no package {', '.join(unknown)}; the packages are {', '.join(BY_KEY)}")
    if not names or len(set(names)) != len(names):
        raise ReleaseError("name each package to release once")
    manifest = check(root)
    major = manifest.mnemic_major
    if mnemic_major is not None:
        if mnemic_major <= manifest.mnemic_major:
            raise ReleaseError(f"--mnemic-major {mnemic_major} is not above the Mnemic major {manifest.mnemic_major}")
        major = mnemic_major

    released: dict[str, Version] = {}
    reasons: dict[str, str] = {}
    for name in names:
        current = manifest.versions[name]
        target = Version.parse(version) if version is not None else current.bump(bump or "")
        if target <= current:
            raise ReleaseError(f"{name} is at {current}, so its release is above it, not {target}")
        released[name] = target
    moved = True
    while moved:
        moved = False
        for link in LINKS:
            if link.dependency in released and link.releases_dependent and link.dependent not in released:
                released[link.dependent] = manifest.versions[link.dependent].bump("patch")
                reasons[link.dependent] = link.dependency
                moved = True
    for key, target in released.items():
        if target.major != major:
            if key in reasons:
                raise ReleaseError(
                    f"{key} moves with {reasons[key]} and would be released at {target}, whose major is not the "
                    f"Mnemic major {major}: name {key} too, with a version of major {major}"
                )
            hint = "" if mnemic_major is not None else " (pass --mnemic-major when Mnemic's major changed)"
            raise ReleaseError(
                f"{key} would be released at {target}, but a package's major is the Mnemic major, {major}{hint}"
            )

    changes: list[tuple[Field, Version]] = []
    for package in PACKAGES:
        if package.key in released:
            changes += [(place, released[package.key]) for place in package.fields(root)]
    for link in LINKS:
        if link.dependency in released:
            changes += [(place, released[link.dependency]) for place in link.fields(root)]
    texts: dict[str, str] = {}
    for place, target in changes:
        texts[place.path] = place.rewrite(texts.get(place.path) or _read(root, place.path), target)
    # Each place is read back from the new texts: a rewrite that changed another place, or missed its own, is refused.
    for place, target in changes:
        found = place.read(texts[place.path])
        if any(value != str(target) for value in found):
            raise ReleaseError(f"{place.describe()} would read {', '.join(found)} after the release, not {target}")
    ordered = {package.key: released[package.key] for package in PACKAGES if package.key in released}
    for key, target in ordered.items():
        package = BY_KEY[key]
        path = package.changelog
        existing = (root / path).read_text(encoding="utf-8") if (root / path).is_file() else None
        if key in reasons:
            dependency = reasons[key]
            lines = [f"Depends on {BY_KEY[dependency].title} {released[dependency]}."]
        else:
            lines = [PLACEHOLDER]
        texts[path] = _with_entry(path, existing, target, lines)
    texts[VERSIONS_FILE] = Manifest(major, {**manifest.versions, **ordered}).dump()
    return Release(ordered, texts, _title(ordered))


def write(root: Path, release: Release) -> None:
    for path, content in release.files.items():
        (root / path).write_text(content, encoding="utf-8", newline="\n")


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("packages", nargs="*", metavar="PACKAGE", help=f"one of {', '.join(BY_KEY)}")
    parser.add_argument("--bump", choices=BUMPS, help="the part of each named package's version to raise")
    parser.add_argument("--version", help="the version every named package is released at")
    parser.add_argument("--mnemic-major", type=int, help="the new Mnemic major, when Mnemic's major changed")
    parser.add_argument("--title-file", type=Path, help="where to write the release commit's title")
    parser.add_argument("--check", action="store_true", help="only check the version files against versions.json")
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent, help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    try:
        if args.check:
            if args.packages or args.bump or args.version or args.mnemic_major:
                raise ReleaseError("--check takes no package and no version")
            check(args.root)
            print("Every version file agrees with versions.json.")
            return 0
        release = prepare(
            args.root, args.packages, bump=args.bump, version=args.version, mnemic_major=args.mnemic_major
        )
    except ReleaseError as error:
        for line in str(error).splitlines():
            print(f"error: {line}", file=sys.stderr)
        return 1
    write(args.root, release)
    if args.title_file is not None:
        args.title_file.write_text(release.title + "\n", encoding="utf-8")
    print(release.title)
    for key in release.versions:
        print(f"Fill in {BY_KEY[key].changelog}: the pull request's check and the release refuse it until then.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
