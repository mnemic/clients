# SPDX-License-Identifier: Apache-2.0
"""Works out the release tags a commit on main calls for, and refuses a release the rules refuse.

`tag_releases.py --base REV [--plan FILE]` compares versions.json at REV with the checked-out commit: every package
whose version changed is released at its new version, which must be the Mnemic major's, above every tag of the
package and not tagged at another commit; its CHANGELOG.md must open with a filled-in entry for it; every version file
must agree with versions.json; a package whose guide the pinned manual holds (the Java build's) is released only while
the spec submodule is checked out at its pin and that guide states the version, and no other, wherever it states one;
and a package that names a version of another (the code generator its client, the OpenTelemetry module its go module)
is released only once that version is tagged, or is tagged before it in the same plan. The plan, written to FILE as
JSON in release order, lists for each tag the package, the version, the tag, the release's title, its notes and whether
the tag already points at the commit. Without --plan, the script only checks, as check.py runs it on a branch before
its merge (`--base origin/main`). The release tooling (mnemic/release-tools) calls `plan` from this checkout on the
merged commit against its first parent and creates the tags, and their GitHub releases, in its order.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from collections.abc import Sequence
from dataclasses import asdict, dataclass
from pathlib import Path

import release
from release import BY_KEY, LINKS, PACKAGES, PLACEHOLDER, VERSIONS_FILE, Manifest, Package, ReleaseError, Version


@dataclass(frozen=True)
class Tag:
    """A tag the commit calls for: create it, unless it already points at the commit, and its GitHub release."""

    package: str
    version: str
    tag: str
    title: str
    notes: str
    exists: bool


def _git(root: Path, *args: str) -> str:
    result = subprocess.run(["git", *args], cwd=root, capture_output=True, text=True, encoding="utf-8")
    if result.returncode != 0:
        raise ReleaseError(f"git {' '.join(args)} failed: {result.stderr.strip()}")
    return result.stdout


def _manifest_at(root: Path, revision: str) -> Manifest | None:
    """versions.json at a revision, or None where the revision has none, before the file was introduced."""
    result = subprocess.run(
        ["git", "show", f"{revision}:{VERSIONS_FILE}"], cwd=root, capture_output=True, text=True, encoding="utf-8"
    )
    if result.returncode != 0:
        if "does not exist" in result.stderr or "exists on disk, but not in" in result.stderr:
            return None
        raise ReleaseError(f"git show {revision}:{VERSIONS_FILE} failed: {result.stderr.strip()}")
    return Manifest.parse(result.stdout, f"{VERSIONS_FILE} at {revision}")


def _tags(root: Path) -> dict[str, str]:
    """Every tag of the repository and the commit it points at."""
    tags: dict[str, str] = {}
    # A lightweight tag names its commit; an annotated one names a tag object, peeled to its commit.
    listing = _git(root, "for-each-ref", "--format=%(refname:strip=2) %(objectname) %(*objectname)", "refs/tags")
    for line in listing.splitlines():
        name, target, peeled = [*line.split(" "), "", ""][:3]
        tags[name] = peeled or target
    return tags


def _released(prefix: str, tags: dict[str, str]) -> dict[Version, str]:
    found: dict[Version, str] = {}
    for name, commit in tags.items():
        if name.startswith(prefix):
            try:
                found[Version.parse(name[len(prefix) :])] = commit
            except ReleaseError:
                continue
    return found


def _notes(root: Path, path: str, version: Version) -> str:
    """The body of the entry CHANGELOG.md opens with, which must be the version's and filled in."""
    file = root / path
    if not file.is_file():
        raise ReleaseError(f"{path} does not exist, and a release needs its entry")
    headings = list(re.finditer(r"^## (.+?)\s*$", file.read_text(encoding="utf-8"), flags=re.MULTILINE))
    if not headings or headings[0][1] != str(version):
        first = headings[0][1] if headings else "nothing"
        raise ReleaseError(f"{path} opens with {first}, not with an entry ## {version}")
    text = file.read_text(encoding="utf-8")
    end = headings[1].start() if len(headings) > 1 else len(text)
    body = text[headings[0].end() : end].strip()
    if not body:
        raise ReleaseError(f"{path}: the entry for {version} is empty")
    if PLACEHOLDER in body:
        raise ReleaseError(f"{path}: the entry for {version} still says {PLACEHOLDER!r}; describe the release")
    return body + "\n"


def _checked_out_at_its_pin(root: Path, folder: str) -> None:
    """Refuses a submodule checked out at another commit than the one HEAD pins, whose pages are not the pin's; a folder
    that is no submodule, as in a repository without one, is read as it is."""
    submodule = folder.split("/", 1)[0]
    listing = _git(root, "ls-tree", "HEAD", submodule).split()
    if len(listing) < 3 or listing[0] != "160000":
        return
    pinned = listing[2]
    checkout = root / submodule
    result = subprocess.run(
        ["git", "-C", str(checkout), "rev-parse", "--show-toplevel", "HEAD"],
        capture_output=True,
        text=True,
        encoding="utf-8",
    )
    lines = result.stdout.split()
    if result.returncode != 0 or len(lines) != 2 or Path(lines[0]).resolve() != checkout.resolve():
        raise ReleaseError(f"{submodule}/ is not checked out: run git submodule update --init {submodule}")
    if lines[1] != pinned:
        raise ReleaseError(
            f"{submodule}/ is checked out at {lines[1][:12]}, not at {pinned[:12]}, the commit HEAD pins: run git "
            f"submodule update --init {submodule}"
        )


def _guide_refusals(root: Path, package: Package, version: Version) -> list[str]:
    """Why the pinned guide of a package refuses its release at a version: each place that states another version, or
    that it states none, as a guide whose coordinates moved where the forms do not read would."""
    guide = package.guide
    if guide is None:
        return []
    _checked_out_at_its_pin(root, guide.folder)
    statements = guide.statements(root)
    if not statements:
        return [f"{guide.folder}/ states no version of the {package.title.removeprefix('the ')}'s artifacts"]
    return [
        f"{page}:{line} states {stated} ({what}), not the {package.key} {version} this commit releases: pin a manual "
        "whose guide states it"
        for page, line, what, stated in statements
        if stated != str(version)
    ]


def plan(root: Path, base: str) -> list[Tag]:
    """The tags the checked-out commit calls for against the base revision, in release order."""
    head = _git(root, "rev-parse", "HEAD").strip()
    manifest = release.check(root)
    before = _manifest_at(root, base)
    if before is None:
        # The commit that brings versions.json records the versions the packages have; it releases nothing.
        return []
    tags = _tags(root)
    failures: list[str] = []
    chosen: dict[str, Version] = {}
    planned: list[Tag] = []
    for package in PACKAGES:
        version = manifest.versions[package.key]
        previous = before.versions[package.key]
        if version == previous:
            continue
        try:
            if version < previous:
                raise ReleaseError(f"{package.key} goes from {previous} down to {version}")
            if version.major != manifest.mnemic_major:
                raise ReleaseError(
                    f"{package.key} {version} is not of the Mnemic major {manifest.mnemic_major} versions.json holds"
                )
            released = _released(package.tag_prefix, tags)
            tag = package.tag(version)
            exists = False
            if version in released:
                if released[version] != head:
                    raise ReleaseError(f"{tag} already exists, at {released[version][:12]}; a version is released once")
                exists = True
            elif released and max(released) > version:
                raise ReleaseError(f"{package.key} {version} is not above its last release, {max(released)}")
            notes = _notes(root, package.changelog, version)
            refusals = _guide_refusals(root, package, version)
            if refusals:
                raise ReleaseError("\n".join(refusals))
            chosen[package.key] = version
            title = package.title[len("the ") :] if package.title.startswith("the ") else package.title
            planned.append(
                Tag(package.key, str(version), tag, f"{title[0].upper()}{title[1:]} {version}", notes, exists)
            )
        except ReleaseError as error:
            failures.append(str(error))
    # A package naming a version of another is released only after that version: tagged already, or earlier here.
    for link in LINKS:
        if link.dependent not in chosen:
            continue
        needed = manifest.versions[link.dependency]
        dependency = BY_KEY[link.dependency]
        if link.dependency in chosen or needed in _released(dependency.tag_prefix, tags):
            continue
        failures.append(
            f"{link.dependent} names {link.dependency} {needed}, which is not tagged and not released by this commit: "
            f"release {link.dependency} {needed} first"
        )
    if failures:
        raise ReleaseError("\n".join(failures))
    return planned


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--base", required=True, help="the revision the checked-out commit is compared with")
    parser.add_argument("--plan", type=Path, help="where to write the tags to create, as JSON in release order")
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent, help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    try:
        tags = plan(args.root, args.base)
    except ReleaseError as error:
        for line in str(error).splitlines():
            print(f"error: {line}", file=sys.stderr)
        return 1
    for tag in tags:
        print(f"{tag.tag}{' (already tagged at this commit)' if tag.exists else ''}")
    if not tags:
        print("This commit releases nothing.")
    if args.plan is not None:
        args.plan.write_text(json.dumps([asdict(tag) for tag in tags], indent=2) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
