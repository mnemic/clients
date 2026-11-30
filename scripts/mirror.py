# SPDX-License-Identifier: Apache-2.0
"""Splits a package's directory into the history of a read-only mirror repository, and checks what the mirror and its
archives hold.

A registry that reads a package only from the root of a repository (Packagist) reads it from a mirror whose history is
the directory's: one commit for every commit of the source's first-parent history that changed the directory, holding
the directory's tree at that commit, with the source commit's author, committer, encoding and message, byte for byte,
and the previous mirror commit as its one parent. The split is a function of the source commits alone, so it is the
same on every machine and every run, and anyone can recompute a mirror commit from the source repository.

`mirror.py split --prefix DIR --rev REV` writes the mirror commits of REV's first-parent history into the repository
and prints the mirror commit of REV.

`mirror.py plan --prefix DIR --main REF --tag TAG --tag-prefix PREFIX --mirror URL [--output FILE]` works out what a
release pushes to the mirror: the mirror commit of the release tag TAG, which must be on REF's first-parent history,
for the mirror's main and for the tag TAG holds after PREFIX. It refuses a mirror whose history diverged: a main that
is no commit of the split, a tag that is not the split of the source's release tag of that version, or any other branch.
The plan, written to FILE as JSON, lists the refspecs to push, none on a rerun that finds the mirror up to date.

`mirror.py check-archive ARCHIVE --source REV` checks a zip archive of REV, a commit or a tree, as GitHub serves it:
one top-level directory holding every file of REV's tree that `git archive` keeps, each byte for byte with its
executable bit, nothing else, and the commit's identifier as the archive's comment when REV is a commit.

The script needs only the Python standard library (3.11 or later) and git.
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
import re
import subprocess
import sys
import tarfile
import tempfile
import zipfile
from collections.abc import Sequence
from dataclasses import asdict, dataclass
from pathlib import Path, PurePosixPath

_VERSION = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
# The headers a mirror commit takes from its source commit, in the order the source holds them; the tree and the parent
# are the mirror's own, and a signature or a merged tag signs the source commit, not the mirror's.
_KEPT_HEADERS = (b"author", b"committer", b"encoding")
_DROPPED_HEADERS = (b"tree", b"parent", b"gpgsig", b"gpgsig-sha256", b"mergetag")


class MirrorError(Exception):
    """A split, a plan or an archive that the rules refuse; the message says why."""


def _git(root: Path, *args: str, stdin: bytes | None = None, env: dict[str, str] | None = None) -> bytes:
    # The archive and the objects are read as git stores them, whatever line-end conversion the machine configures.
    result = subprocess.run(
        ["git", "-c", "core.autocrlf=false", "-c", "core.eol=lf", *args],
        cwd=root,
        input=stdin,
        capture_output=True,
        env=env,
    )
    if result.returncode != 0:
        raise MirrorError(f"git {' '.join(args)} failed: {result.stderr.decode('utf-8', 'replace').strip()}")
    return result.stdout


def _text(root: Path, *args: str) -> str:
    return _git(root, *args).decode("utf-8").strip()


def _hash_algorithm(root: Path) -> str:
    return _text(root, "rev-parse", "--show-object-format")


def _object_id(algorithm: str, kind: bytes, body: bytes) -> str:
    return hashlib.new(algorithm, kind + b" " + str(len(body)).encode() + b"\0" + body).hexdigest()


def _read_objects(root: Path, ids: Sequence[str]) -> dict[str, bytes]:
    """The contents of objects, through one `git cat-file --batch`."""
    if not ids:
        return {}
    output = _git(root, "cat-file", "--batch", stdin="".join(f"{oid}\n" for oid in ids).encode())
    contents: dict[str, bytes] = {}
    position = 0
    for oid in ids:
        end = output.index(b"\n", position)
        header = output[position:end].split(b" ")
        if len(header) != 3:
            raise MirrorError(f"git cat-file has no object {oid}")
        size = int(header[2])
        contents[oid] = output[end + 1 : end + 1 + size]
        position = end + 1 + size + 1
    return contents


# --- The split -----------------------------------------------------------------------------------------------------


def mirror_commit(source: bytes, tree: str, parent: str | None) -> bytes:
    """The body of the mirror commit of a source commit's body: the directory's tree, the previous mirror commit as its
    parent, and the source's author, committer, encoding and message unchanged."""
    head, separator, message = source.partition(b"\n\n")
    if not separator:
        head, message = source.rstrip(b"\n"), b""
    headers: list[tuple[bytes, bytes]] = []
    for line in head.split(b"\n"):
        if line.startswith(b" ") and headers:
            # A multi-line header (a signature) continues on lines that start with a space.
            headers[-1] = (headers[-1][0], headers[-1][1] + b"\n" + line)
            continue
        key, _, value = line.partition(b" ")
        headers.append((key, value))
    kept: list[tuple[bytes, bytes]] = []
    for key, value in headers:
        if key in _KEPT_HEADERS:
            kept.append((key, value))
        elif key not in _DROPPED_HEADERS:
            raise MirrorError(
                f"a source commit has the header {key.decode('utf-8', 'replace')!r}, which the split has no rule for"
            )
    for key in (b"author", b"committer"):
        if sum(1 for name, _ in kept if name == key) != 1:
            raise MirrorError(f"a source commit does not have exactly one {key.decode()}")
    body = f"tree {tree}\n".encode()
    if parent is not None:
        body += f"parent {parent}\n".encode()
    body += b"".join(key + b" " + value + b"\n" for key, value in kept)
    return body + b"\n" + message


@dataclass(frozen=True)
class Split:
    """A split of one first-parent history: the mirror's commits, oldest first, and the mirror commit of every source
    commit from the first that holds the directory."""

    commits: list[str]
    of: dict[str, str]


def split(root: Path, prefix: str, rev: str) -> Split:
    """Writes the mirror commits of the first-parent history of `rev` into the repository and returns them."""
    prefix = PurePosixPath(prefix).as_posix().strip("/")
    if not prefix or prefix.startswith("."):
        raise MirrorError(f"{prefix!r} is not a directory of the repository")
    chain = _text(root, "rev-list", "--first-parent", "--reverse", f"{rev}^{{commit}}").split()
    listing = _git(
        root,
        "cat-file",
        "--batch-check=%(objectname) %(objecttype)",
        stdin="".join(f"{c}:{prefix}\n" for c in chain).encode(),
    ).decode("utf-8")
    trees: list[str | None] = []
    for source, line in zip(chain, listing.splitlines(), strict=True):
        if line.endswith(" missing"):
            trees.append(None)
            continue
        oid, kind = line.split(" ")
        if kind != "tree":
            raise MirrorError(f"{prefix} is a {kind} at {source}, not a directory")
        trees.append(oid)
    kept = [
        source
        for index, source in enumerate(chain)
        if trees[index] is not None and (index == 0 or trees[index] != trees[index - 1])
    ]
    sources = _read_objects(root, kept)
    algorithm = _hash_algorithm(root)
    commits: list[str] = []
    bodies: dict[str, bytes] = {}
    of: dict[str, str] = {}
    seen = False
    previous: str | None = None
    for index, source in enumerate(chain):
        tree = trees[index]
        if tree is None:
            if seen:
                raise MirrorError(
                    f"{prefix}/ is gone at {source}, after commits that held it; a mirror's history keeps its tree"
                )
            continue
        seen = True
        if previous is None or tree != trees[index - 1]:
            body = mirror_commit(sources[source], tree, previous)
            previous = _object_id(algorithm, b"commit", body)
            commits.append(previous)
            bodies[previous] = body
        of[source] = previous
    if not commits:
        raise MirrorError(f"no commit of {rev}'s first-parent history holds {prefix}/")
    _write_commits(root, algorithm, bodies)
    return Split(commits, of)


def _write_commits(root: Path, algorithm: str, bodies: dict[str, bytes]) -> None:
    """Writes the commit objects through one `git hash-object`, which checks each and must name it as computed."""
    with tempfile.TemporaryDirectory() as directory:
        paths: list[str] = []
        for index, body in enumerate(bodies.values()):
            path = Path(directory, f"{index}.commit")
            path.write_bytes(body)
            paths.append(str(path))
        written = (
            _git(
                root,
                "hash-object",
                "-t",
                "commit",
                "-w",
                "--no-filters",
                "--stdin-paths",
                stdin="".join(f"{p}\n" for p in paths).encode(),
            )
            .decode("utf-8")
            .split()
        )
    if written != list(bodies):
        raise MirrorError(f"git wrote the mirror commits as other objects than the split computed with {algorithm}")


# --- The plan of a release -----------------------------------------------------------------------------------------


@dataclass(frozen=True)
class Plan:
    """What a release pushes to the mirror: the commit, its tree, the mirror's tag and main before the push, and the
    refspecs to push, atomically and never forced."""

    commit: str
    tree: str
    tag: str
    main: str | None
    push: list[str]


def _remote_refs(root: Path, url: str) -> dict[str, str]:
    """The mirror's refs and the commits they name, an annotated tag peeled to its commit."""
    refs: dict[str, str] = {}
    peeled: dict[str, str] = {}
    # A mirror that does not exist asks for credentials over HTTPS; the read is anonymous, so it fails instead.
    listing = _git(root, "ls-remote", url, env={**os.environ, "GIT_TERMINAL_PROMPT": "0"}).decode("utf-8")
    for line in listing.splitlines():
        oid, _, ref = line.partition("\t")
        if ref.endswith("^{}"):
            peeled[ref[: -len("^{}")]] = oid
        else:
            refs[ref] = oid
    return {ref: peeled.get(ref, oid) for ref, oid in refs.items()}


def plan(root: Path, prefix: str, main: str, tag: str, tag_prefix: str, mirror: str) -> Plan:
    """The pushes that bring the mirror to the release `tag`, refusing a mirror that is not a split of `main`."""
    if not tag.startswith(tag_prefix) or _VERSION.fullmatch(tag[len(tag_prefix) :]) is None:
        raise MirrorError(f"{tag} is not a release tag {tag_prefix}MAJOR.MINOR.PATCH")
    version = tag[len(tag_prefix) :]
    result = split(root, prefix, main)
    source = _text(root, "rev-parse", f"{tag}^{{commit}}")
    if source not in result.of:
        raise MirrorError(f"{tag} is not on the first-parent history of {main} at a commit that holds {prefix}/")
    commit = result.of[source]
    tree = _text(root, "rev-parse", f"{commit}^{{tree}}")
    if tree != _text(root, "rev-parse", f"{tag}:{prefix}"):
        raise MirrorError(f"the mirror commit {commit} does not hold {prefix}/ as {tag} does")
    position = {oid: index for index, oid in enumerate(result.commits)}
    releases: dict[str, str] = {}
    for line in _text(
        root, "for-each-ref", "--format=%(refname:strip=2) %(objectname) %(*objectname)", f"refs/tags/{tag_prefix}*"
    ).splitlines():
        name, target, peeled = [*line.split(" "), "", ""][:3]
        releases[name[len(tag_prefix) :]] = peeled or target

    failures: list[str] = []
    current_main: str | None = None
    current_tag: str | None = None
    for ref, oid in sorted(_remote_refs(root, mirror).items()):
        if ref == "HEAD" or ref.startswith("refs/pull/"):
            continue
        if ref == "refs/heads/main":
            current_main = oid
        elif ref.startswith("refs/tags/"):
            name = ref[len("refs/tags/") :]
            expected = result.of.get(releases.get(name, ""))
            if expected is None:
                failures.append(
                    f"the mirror's tag {name} is no release: {main} has no {tag_prefix}{name} that holds {prefix}/"
                )
            elif oid != expected:
                failures.append(
                    f"the mirror's tag {name} is {oid}, but {tag_prefix}{name} splits to {expected}: "
                    "the mirror's history diverged"
                )
            if name == version:
                current_tag = oid
        else:
            failures.append(f"the mirror holds {ref}, which no release made; it holds main and the release tags alone")
    if current_main is not None and current_main not in position:
        failures.append(
            f"the mirror's main is {current_main}, which is no commit of the split of {main}: its history diverged"
        )
    if failures:
        raise MirrorError("\n".join(failures))
    push: list[str] = []
    # A rerun of an older release leaves a main that a newer release moved on where it is.
    if current_main is None or position[current_main] < position[commit]:
        push.append(f"{commit}:refs/heads/main")
    if current_tag is None:
        push.append(f"{commit}:refs/tags/{version}")
    return Plan(commit, tree, version, current_main, push)


# --- The archive ---------------------------------------------------------------------------------------------------


def _archived_paths(root: Path, source: str) -> set[str]:
    """The files `git archive` writes for `source`, by the attributes of its own tree alone, as a server that holds the
    repository bare writes them."""
    local = Path(_text(root, "rev-parse", "--path-format=absolute", "--git-path", "info/attributes"))
    if local.is_file() and local.read_bytes().strip():
        raise MirrorError(
            f"{local} would decide what git archive leaves out, and the archive's own tree alone decides it"
        )
    with tempfile.TemporaryDirectory() as directory:
        empty = Path(directory, "attributes")
        empty.write_bytes(b"")
        env = {**os.environ, "GIT_ATTR_NOSYSTEM": "1"}
        tar = _git(root, "-c", f"core.attributesFile={empty.as_posix()}", "archive", "--format=tar", source, env=env)
    with tarfile.open(fileobj=io.BytesIO(tar)) as archive:
        return {
            member.name for member in archive.getmembers() if not member.isdir() and member.name != "pax_global_header"
        }


def check_archive(root: Path, archive: Path, source: str) -> list[str]:
    """Refuses a zip archive that is not `source`'s as `git archive` writes it under one top-level directory; returns
    the paths of the tree the archive leaves out."""
    kind = _text(root, "cat-file", "-t", source)
    if kind not in ("commit", "tree"):
        raise MirrorError(f"{source} is a {kind}, not a commit or a tree")
    commit = _text(root, "rev-parse", f"{source}^{{commit}}") if kind == "commit" else None
    tree: dict[str, tuple[str, str]] = {}
    for entry in _git(root, "ls-tree", "-r", "-z", source).split(b"\0"):
        if not entry:
            continue
        fields, _, path = entry.decode("utf-8").partition("\t")
        mode, _, oid = fields.split(" ")
        if mode not in ("100644", "100755"):
            raise MirrorError(f"{path} has the mode {mode}; the package holds regular files alone")
        tree[path] = (mode, oid)
    expected = _archived_paths(root, source)
    failures: list[str] = [
        f"git archive writes {path}, which is not a file of the tree" for path in sorted(expected - tree.keys())
    ]

    with zipfile.ZipFile(archive) as opened:
        comment = opened.comment.decode("ascii", "replace")
        if comment != (commit or ""):
            failures.append(
                f"the archive's comment is {comment!r}, not {commit or 'empty'}: it is not the archive of {source}"
            )
        names = [info.filename for info in opened.infolist()]
        tops = {name.split("/", 1)[0] for name in names}
        if len(tops) != 1 or any("/" not in name for name in names):
            raise MirrorError(f"the archive holds {', '.join(sorted(tops))} at its top, not one directory")
        files: dict[str, zipfile.ZipInfo] = {}
        for info in opened.infolist():
            path = info.filename.split("/", 1)[1]
            if info.is_dir() or not path:
                continue
            parts = PurePosixPath(path).parts
            if path.startswith("/") or ".." in parts:
                raise MirrorError(f"the archive holds {info.filename}, outside its directory")
            files[path] = info
        failures += [f"the archive lacks {path}" for path in sorted(expected - files.keys())]
        failures += [
            f"the archive holds {path}, which git archive leaves out" for path in sorted(files.keys() - expected)
        ]
        common = sorted(expected & files.keys() & tree.keys())
        blobs = _read_objects(root, [tree[path][1] for path in common])
        for path in common:
            mode, oid = tree[path]
            if opened.read(files[path]) != blobs[oid]:
                failures.append(f"{path} in the archive differs from the tree's")
            executable = bool((files[path].external_attr >> 16) & 0o111)
            if executable != (mode == "100755"):
                failures.append(f"{path} is {'' if executable else 'not '}executable in the archive, unlike the tree's")
    if failures:
        raise MirrorError("\n".join(failures))
    return sorted(tree.keys() - expected)


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent, help=argparse.SUPPRESS)
    commands = parser.add_subparsers(dest="command", required=True)
    split_command = commands.add_parser("split", help="write the split of REV's history and print REV's mirror commit")
    split_command.add_argument("--prefix", required=True, help="the package's directory, such as php")
    split_command.add_argument("--rev", required=True, help="the source revision, such as php-v1.2.3")
    plan_command = commands.add_parser("plan", help="work out what a release pushes to the mirror")
    plan_command.add_argument("--prefix", required=True, help="the package's directory, such as php")
    plan_command.add_argument(
        "--main", required=True, help="the source's main, whose first-parent history holds every release"
    )
    plan_command.add_argument("--tag", required=True, help="the release tag, such as php-v1.2.3")
    plan_command.add_argument("--tag-prefix", required=True, help="what the release tags start with, such as php-v")
    plan_command.add_argument("--mirror", required=True, help="the mirror repository's URL")
    plan_command.add_argument("--output", type=Path, help="where to write the plan as JSON")
    archive_command = commands.add_parser("check-archive", help="check a zip archive against the tree it archives")
    archive_command.add_argument("archive", type=Path)
    archive_command.add_argument(
        "--source", required=True, help="the commit or tree the archive holds, such as HEAD:php"
    )
    args = parser.parse_args(argv)
    # A path may hold characters the console's code page cannot encode, such as a Windows console's cp1252: they
    # print escaped rather than fail the check that names them.
    for stream in (sys.stdout, sys.stderr):
        if isinstance(stream, io.TextIOWrapper):
            stream.reconfigure(errors="backslashreplace")
    try:
        if args.command == "split":
            result = split(args.root, args.prefix, args.rev)
            source = _text(args.root, "rev-parse", f"{args.rev}^{{commit}}")
            if source not in result.of:
                raise MirrorError(f"{args.rev} does not hold {args.prefix}/")
            print(result.of[source])
        elif args.command == "plan":
            result_plan = plan(args.root, args.prefix, args.main, args.tag, args.tag_prefix, args.mirror)
            print(f"{args.tag} is the mirror commit {result_plan.commit}, tree {result_plan.tree}.")
            for refspec in result_plan.push or ["nothing: the mirror holds the release already"]:
                print(f"Push {refspec}")
            if args.output is not None:
                args.output.write_text(json.dumps(asdict(result_plan), indent=2) + "\n", encoding="utf-8")
        else:
            left_out = check_archive(args.root, args.archive, args.source)
            print(f"{args.archive} holds {args.source} as git archive writes it.")
            for path in left_out:
                print(f"Left out by export-ignore: {path}")
    except MirrorError as error:
        for line in str(error).splitlines():
            print(f"error: {line}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
