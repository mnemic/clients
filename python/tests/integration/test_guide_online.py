# SPDX-License-Identifier: Apache-2.0
"""The Python guide's examples, run as written against the live TLS test server, as a reader follows the guide.

The guide is the pinned manual's `Clients/Python/`, or the folder `MNEMIC_GUIDE_DIR` names, and the manual it belongs to
is the folder two levels up, which holds `quickstart.md` and `MqlReference/sample-database.md`. Its pages are the README
and the pages its `## Pages` list links, in that order: a page of the folder the list does not link fails, as does a
listed page the folder lacks.

The guide runs as one project, in one folder, and every page runs on the database the README made, as readers come
to it, in three runs:

1. The README runs first, on a database that does not exist yet, which its first connection as `sa` creates, as the
   quickstart's does; then every page runs in the list's order on the same database.
2. The whole guide runs a second time, as a reader who goes back to any example once the guide is done would run it,
   and every example prints what its page shows again (STYLE.md rule 18): what a later page writes never changes what
   an earlier one prints. A `##` section whose program begins a migration, which runs once, runs no more.
3. Each page after the README runs once more on a database of its own, which only the README made, run there again,
   as a reader who comes to the page from the README and from no other page runs it, and with no variable another
   page's `export` set: what an earlier page writes never changes what a later one prints either.

After the first run, the lines that set the project up, `python -m venv` and `pip install`, run no more. A
page after the README migrates the database only in the closing section of `codegen.md` (STYLE.md rule 15), which
runs after all three, last, on the guide's database. After every other program of a page after the README, the
database is what the README made, its catalog, its rows without their `Meta` and its temporal versions valid now or
later with their validity (`_state`), so a program that changes it puts back what it changed (STYLE.md rule 18).
A program that begins a migration runs a second time right after its first run on a database, and must then fail
with `SCHEMA_LEVEL_MISMATCH`, which its section names and links (STYLE.md rules 11 and 18). A page's blocks run in
order:

- A fence's language is the first word of its info string, and a word the test cannot classify fails with the page and
  line. A block whose info string holds `no-run` is shown and never run.
- A block titled `title="<file>"` is written into the project folder at that path, in any language.
- A command of a `shell`, `bash` or `sh` block runs as a reader's terminal would, a line that ends in a backslash
  continued on the next, and a command the test cannot run fails: `python -m venv .venv` makes the project's virtual
  environment from this interpreter, `pip install` installs into it, with the client's local wheel in place of the
  `mnemic` the registry would give and any other package at the version and the hashes `uv.lock` holds, whose `guide`
  group names what the pages alone need, `python <file>.py` runs that file with the environment's interpreter,
  `mnemic-codegen` runs the command the environment installed, `openssl`, which Windows does not ship, fails, since a
  page makes a certificate in a program with what pip installs, `export NAME=value` sets a variable for the programs and
  commands after it, and a line that activates the environment does
  nothing, since the test names the environment's programs itself. A `powershell` or `pwsh` block is the twin of the
  shell block before it, which ran in its place.
- An untitled `python` block runs as a program of its own, with the environment's interpreter once the README made
  one, and a generated module's block is compared with the module the command wrote.
- Every program and command gets `MNEMIC_URL`, the guide's database on the TLS server with that server's fingerprint,
  the variables the guide's `export` lines set, and nothing of the reader's own `MNEMIC_URL` or
  `MNEMIC_TLS_FINGERPRINT`. An `export` that gives the user or the password the quickstart's `MNEMIC_URL` names gives
  the TLS server's, as `MNEMIC_URL` names that server in place of the quickstart's. A program that connects to a URL
  written into it, rather than to `MNEMIC_URL`, fails, and so does a command given `--url`; a URL that constants alone
  make and that the client refuses before any socket opens, which a program only parses, stays allowed.
- A `text` block after a paragraph that ends "It prints:" is compared with what the block before it printed on standard
  output, by the grammar the manual's `.tooling/STYLE.md#what-an-output-matches` owns. Every program and command of the
  README is followed by one, and so is the first of every other page, its lead example.

The README installs the client as the test mirrors it, its first `## Install` block `pip install mnemic` alone. Once
it ran, the database's catalog equals what `sample-database.md`'s setup script and data make in a second database,
collection by collection as `DESCRIBE COLLECTION` gives it, enum by enum and index by index. The quickstart sets
`MNEMIC_URL`, the one variable every program reads. The harness's own tests run it on the guides of `guide_fixtures/`,
and its output grammar on the walker's own fixture page.
"""

from __future__ import annotations

import ast
import functools
import hashlib
import itertools
import os
import pathlib
import re
import shlex
import shutil
import subprocess
import sys
import urllib.parse
from collections.abc import Callable, Iterator
from dataclasses import dataclass
from typing import Any, Final, NoReturn

import pytest

import mnemic
from mnemic._lexer import scan
from mnemic._url import UrlError, parse_url
from support.server import unique_name, with_database

_REPOSITORY: Final = pathlib.Path(__file__).resolve().parents[3]
_PROJECT: Final = pathlib.Path(__file__).resolve().parents[2]
"""The client's own project, whose wheel the guide installs."""
GUIDE: Final = pathlib.Path(os.environ.get("MNEMIC_GUIDE_DIR") or _REPOSITORY / "spec" / "Clients" / "Python")
MANUAL: Final = GUIDE.parents[1]
"""The manual the guide belongs to, which holds the quickstart, the sample database and the walker's fixtures."""
FIXTURES: Final = pathlib.Path(__file__).resolve().parent / "guide_fixtures"
"""The guides the harness's own tests run, and `manual/`, the pages of a manual they check."""
_TIMEOUT: Final = 120
_TEMPLATE_STRINGS: Final[bool] = sys.version_info >= (3, 14)
"""Whether this interpreter has t-strings, which some examples are written in."""

_FENCE: Final = re.compile(r"^```(\w*)([^\n]*)\n(.*?)^```$", re.MULTILINE | re.DOTALL)
_TITLE: Final = re.compile(r'(?:^|\s)title="([^"]+)"(?:\s|$)')
_LISTED: Final = re.compile(r"^[-*] \[[^\]\n]+\]\(([^)\s/#]+\.md)\)")
"""A page of the README's `## Pages` list: an item that begins with a link to a page of the folder."""
_HEADER: Final = re.compile(r"^# Generated by mnemic-codegen from Mnemic \S+: database '\w+', schema level \d+\.$")
_GENERATED: Final = "shop_models.py"
_INSTALL: Final = "pip install mnemic"
"""The install command, which the README's first `## Install` block holds alone for the site's landing page."""
_REQUIREMENT: Final = re.compile(r"(?P<name>[A-Za-z0-9_.-]+)(?P<extras>\[[^\]]*\])?(?P<rest>.*)")
_RUN: Final = re.compile(r"python (\S+\.py)")

_SHELLS: Final = frozenset({"shell", "bash", "sh"})
"""The fences whose lines run."""
_TWINS: Final = frozenset({"powershell", "pwsh"})
"""The fences of a shell block's PowerShell twin, which runs in its place."""
_SHOWN: Final = frozenset({"text", "sql", "json", "toml", "xml", "yaml"})
"""The fences shown and never run."""
_CONNECTS: Final = frozenset({"connect", "ConnectionPool", "AsyncConnectionPool"})
"""The calls that open connections to the URL they are given first."""
_ACTIVATIONS: Final = frozenset({"source .venv/bin/activate", ". .venv/bin/activate"})
"""The lines that activate the project's environment, whose programs the test names itself."""
_ASSIGNMENT: Final = re.compile(r"(?P<name>[A-Za-z_][A-Za-z0-9_]*)=(?P<value>.*)", re.DOTALL)
_QUICKSTART_URL: Final = re.compile(r"tcps?://(?P<user>[^:@/\s\"']+):(?P<password>[^@/\s\"']+)@")
"""The user and password of the URL the quickstart's shell blocks write for its server."""
_HEADING: Final = re.compile(r"^## .*$", re.MULTILINE)
_MIGRATION: Final = "BEGIN MIGRATION"
_MISMATCH: Final = "SCHEMA_LEVEL_MISMATCH"
"""The code a migration fails with on a database it already migrated, so a migration's program run again."""
_MISMATCH_LINK: Final = "errors.md#schema_level_mismatch"
"""The anchor a section that migrates links, where it says what its program fails with when it runs again."""
_CLOSING_PAGE: Final = "codegen.md"
"""The page whose closing section is the one place after the README that migrates the database (STYLE.md rule 15)."""
_FIRST: Final = "first"
"""A page's first run: every block but the closing section's, which waits for the end."""
_AGAIN: Final = "again"
"""A page's second run, once the whole guide ran: every block but a migrating section's and the project's setup."""
_ALONE: Final = "alone"
"""A page's run on a database only the README made, after the README ran there again: every block but the closing
section's and the project's setup."""
_LAST: Final = "last"
"""The closing section's run, after every other run of every page."""
_SETUP: Final = frozenset({_AGAIN, _ALONE})
"""The runs that set the project up no more, since the first run did."""
_PLACEHOLDERS: Final = {
    "<uuid>": r"[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}",
    "<instant>": r"[0-9]{4}-[0-9]{2}-[0-9]{2}[T ][0-9]{2}:[0-9]{2}(?::[0-9]{2}(?:[.,][0-9]+)?)?"
    r"(?: ?(?:Z|UTC|[+-][0-9]{2}(?::?[0-9]{2})?))*(?:\[[^\]]+\])?",
    "<n>": r"-?[0-9]+(?:\.[0-9]+)?",
    "<hex>": r"[0-9A-Fa-f]+",
    "<fingerprint>": r"[0-9A-Fa-f]{64}",
}
"""What an output block's placeholders stand for inside a line, as the output grammar writes them: a digit is `[0-9]`,
never a class that also matches another script's digits."""


def _fault(message: str) -> NoReturn:
    raise AssertionError(message)


def _read(path: pathlib.Path) -> str:
    """A page's text, cut into lines as the output grammar cuts them: a carriage return before a line feed is dropped,
    and one inside a line stays part of it, which a read in text mode would turn into a line break."""
    return path.read_bytes().decode("utf-8").replace("\r\n", "\n")


def _text(output: bytes) -> str:
    """What a program printed, cut into lines the same way."""
    return output.decode("utf-8", errors="replace").replace("\r\n", "\n")


@dataclass(frozen=True)
class _Block:
    """One fenced block of a page: its language, the file its title names, its text, the line it opens on, whether it
    shows what a program prints, a `text` block after a paragraph that ends "It prints:", and whether its info string
    says `no-run`."""

    language: str
    title: str
    code: str
    line: int
    output: bool
    no_run: bool


def _blocks(page: str, text: str, *, strict: bool = True) -> list[_Block]:
    """A page's fenced blocks in order. On a page of the guide, a first word the test cannot classify fails, and so
    does an info string that holds `title=` but not as `title="<file>"`, a title the test would not read."""
    blocks = []
    for match in _FENCE.finditer(text):
        language, info, code = match.group(1), match.group(2), match.group(3)
        line = 1 + text.count("\n", 0, match.start())
        if strict and language != "python" and language not in _SHELLS | _TWINS | _SHOWN:
            _fault(f"{page}:{line}: the fence's first word, {language!r}, names no language the guide test reads")
        title = _TITLE.search(info)
        if title is None and "title=" in info:
            _fault(f'{page}:{line}: the fence\'s title is not written title="<file>": {info}')
        before = text[: match.start()].rstrip()
        last = before[before.rfind("\n") + 1 :]
        output = language == "text" and last.endswith("It prints:")
        no_run = "no-run" in info.split()
        blocks.append(_Block(language, title.group(1) if title else "", code, line, output, no_run))
    return blocks


def _section(text: str, heading: str) -> str:
    """A page's `## heading` section, its heading line included, up to the next `##` heading."""
    lines = text.split("\n")
    if f"## {heading}" not in lines:
        _fault(f'the page has no "## {heading}" section')
    start = lines.index(f"## {heading}")
    end = next((i for i in range(start + 1, len(lines)) if lines[i].startswith("## ")), len(lines))
    return "\n".join(lines[start:end])


def _headings(text: str) -> list[int]:
    """The lines of a page's `##` headings outside a block, which cut it into sections."""
    fences = [(match.start(), match.end()) for match in _FENCE.finditer(text)]
    return [
        1 + text.count("\n", 0, match.start())
        for match in _HEADING.finditer(text)
        if not any(start <= match.start() < end for start, end in fences)
    ]


def _sections(page: str, text: str) -> list[list[tuple[int, _Block]]]:
    """A page's blocks, each with its place among them, cut at each `##` heading outside a block: the blocks before
    the first heading, then each section's."""
    starts = _headings(text)
    sections: list[list[tuple[int, _Block]]] = [[] for _ in range(len(starts) + 1)]
    for index, block in enumerate(_blocks(page, text)):
        sections[sum(1 for start in starts if start < block.line)].append((index, block))
    return sections


def _section_texts(text: str) -> list[str]:
    """A page's text cut at the same headings as its blocks: the text before the first heading, then each section's,
    its heading line included."""
    lines = text.split("\n")
    bounds = [1, *_headings(text), len(lines) + 1]
    return ["\n".join(lines[start - 1 : end - 1]) for start, end in itertools.pairwise(bounds)]


def _migrates(section: list[tuple[int, _Block]]) -> int | None:
    """The line of a section's first program that begins a migration, which runs once: None when none does."""
    return next(
        (
            block.line
            for _, block in section
            if block.language == "python" and not block.no_run and _MIGRATION in block.code
        ),
        None,
    )


def _runs(block: _Block) -> bool:
    """Whether a block runs or is written, rather than shown."""
    return not block.no_run and not block.output and block.language not in _SHOWN | _TWINS


def _held(page: str, sections: list[list[tuple[int, _Block]]]) -> list[bool]:
    """For each section, whether it is the closing section that migrates the database after the README, which runs
    last. A migration on any other page after the README fails, and so does one on the closing page that a later
    section's block would run after."""
    held = []
    for number, section in enumerate(sections):
        line = _migrates(section)
        if line is None or page == "README.md":
            held.append(False)
            continue
        if page != _CLOSING_PAGE:
            _fault(
                f"{page}:{line}: the block runs a migration, which a page after the README runs only in the closing"
                f" section of {_CLOSING_PAGE} (STYLE.md rule 15)"
            )
        later = next((block for rest in sections[number + 1 :] for _, block in rest if _runs(block)), None)
        if later is not None:
            _fault(
                f"{page}:{later.line}: the block runs after the migration on line {line}, which only the page's"
                " closing section runs (STYLE.md rule 15)"
            )
        held.append(True)
    return held


def _pages(guide: pathlib.Path) -> list[str]:
    """The guide's pages in the order they run: the README, then the pages its `## Pages` list links. A page the list
    links that the folder lacks fails, and so does a page of the folder the list does not link."""
    readme = guide / "README.md"
    if not readme.is_file():
        _fault(f"The guide's pages are missing from {guide}: check out the manual, or set MNEMIC_GUIDE_DIR.")
    lines = _read(readme).split("\n")
    if "## Pages" not in lines:
        _fault('README.md: the guide has no "## Pages" list, which names the pages the guide test runs')
    pages = ["README.md"]
    for index in range(lines.index("## Pages") + 1, len(lines)):
        if lines[index].startswith("#"):
            break
        listed = _LISTED.match(lines[index])
        if listed is None:
            continue
        if listed.group(1) in pages:
            _fault(f'README.md:{index + 1}: the "## Pages" list links {listed.group(1)} twice')
        if not (guide / listed.group(1)).is_file():
            _fault(f'README.md:{index + 1}: the "## Pages" list links {listed.group(1)}, which is missing from {guide}')
        pages.append(listed.group(1))
    for path in sorted(guide.glob("*.md")):
        if path.name not in pages:
            unlisted = f'{path.name}:1: README.md\'s "## Pages" list does not link this page'
            _fault(f"{unlisted}, so the guide test would not run it")
    return pages


def _output_lines(text: str) -> list[str]:
    """An output's lines by the output grammar: cut at each line feed, a carriage return before one dropped, the spaces
    and tabs that end each line dropped, and the empty lines that end the output. Any other white space that ends a
    line stays, so such a line matches no line of a page."""
    lines = [line.rstrip(" \t") for line in text.replace("\r\n", "\n").split("\n")]
    while lines and not lines[-1]:
        lines.pop()
    return lines


def _printed_as(shown: str, printed: str) -> bool:
    """Whether a program printed what an output block shows, by the output grammar: line for line, where `<uuid>`,
    `<instant>`, `<n>`, `<hex>` and `<fingerprint>` stand for such a value inside a line, and a line that is exactly
    `...` for any number of lines."""
    want, got = _output_lines(shown), _output_lines(printed)
    placeholders = re.compile("|".join(map(re.escape, _PLACEHOLDERS)))
    patterns = [
        None if line == "..." else re.compile(placeholders.sub(lambda m: _PLACEHOLDERS[m[0]], re.escape(line)))
        for line in want
    ]

    @functools.cache
    def match(w: int, g: int) -> bool:
        if w == len(want):
            return g == len(got)
        pattern = patterns[w]
        if pattern is None:
            return any(match(w + 1, n) for n in range(g, len(got) + 1))
        return g < len(got) and pattern.fullmatch(got[g]) is not None and match(w + 1, g + 1)

    return match(0, 0)


def _literal_connections(code: str) -> list[tuple[int, str]]:
    """The places a program connects to a URL written into it, by line and URL: the first argument of `connect`,
    `ConnectionPool` or `AsyncConnectionPool` that holds a string with `://`, itself or through a name assigned one.
    Only a URL that constants alone make, and that the client refuses before any socket opens, is only parsed and
    makes no connection; a written URL beside anything else, such as a variable or a value read from the
    environment that it falls back from, connects to what the program wrote."""
    tree = ast.parse(code)
    assigned: dict[str, list[ast.expr]] = {}
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name):
                    assigned.setdefault(target.id, []).append(node.value)
        elif (
            isinstance(node, (ast.AnnAssign, ast.NamedExpr))
            and isinstance(node.target, ast.Name)
            and node.value is not None
        ):
            assigned.setdefault(node.target.id, []).append(node.value)

    def strings(expression: ast.expr, seen: frozenset[str]) -> Iterator[str]:
        for part in ast.walk(expression):
            if isinstance(part, ast.Constant) and isinstance(part.value, str):
                yield part.value
            elif isinstance(part, ast.Name) and part.id not in seen:
                for value in assigned.get(part.id, []):
                    yield from strings(value, seen | {part.id})

    def constant(expression: ast.expr, seen: frozenset[str]) -> str | None:
        """The text an expression always has when constants alone make it: a string, a name assigned such text once,
        and a `+` or an f-string of them; None for anything else."""
        if isinstance(expression, ast.Constant):
            return expression.value if isinstance(expression.value, str) else None
        if isinstance(expression, ast.Name):
            values = assigned.get(expression.id, [])
            if expression.id in seen or len(values) != 1:
                return None
            return constant(values[0], seen | {expression.id})
        if isinstance(expression, ast.BinOp) and isinstance(expression.op, ast.Add):
            left, right = constant(expression.left, seen), constant(expression.right, seen)
            return None if left is None or right is None else left + right
        if isinstance(expression, ast.JoinedStr):
            parts = [constant(part, seen) for part in expression.values]
            return None if None in parts else "".join(part for part in parts if part is not None)
        return None

    found = []
    for node in ast.walk(tree):
        if not isinstance(node, ast.Call):
            continue
        name = node.func.attr if isinstance(node.func, ast.Attribute) else getattr(node.func, "id", None)
        url = node.args[0] if node.args else next((k.value for k in node.keywords if k.arg == "url"), None)
        if name not in _CONNECTS or url is None:
            continue
        written = [text for text in strings(url, frozenset()) if "://" in text]
        if not written:
            continue
        whole = constant(url, frozenset())
        if whole is not None:
            try:
                parse_url(whole)
            except UrlError:
                continue
        found.append((node.lineno, written[0]))
    return found


class _Servers:
    def __init__(self, secure: str, fingerprint: str) -> None:
        self.secure = secure
        self.fingerprint = fingerprint.replace(":", "").replace(" ", "")

    def mnemic_url(self, database: str) -> str:
        """The `MNEMIC_URL` every program gets: its database on the TLS server, with that server's fingerprint."""
        return f"{with_database(self.secure, database)}?fingerprint={self.fingerprint}"

    def drop(self, database: str) -> None:
        """Drops a database a run made, once the run is done with it."""
        with mnemic.connect(self.mnemic_url("")) as server:
            server.execute(f"DROP DATABASE [{database}]")


@pytest.fixture(scope="module")
def servers(tls_url: str, tls_fingerprint: str) -> _Servers:
    return _Servers(tls_url, tls_fingerprint)


@pytest.fixture
def created(servers: _Servers) -> Iterator[list[str]]:
    """The databases a test's guide uses, dropped from the TLS server when the test ends."""
    names: list[str] = []
    yield names
    with mnemic.connect(servers.mnemic_url("")) as server:
        existing = {row["Name"] for row in server.query("LIST DATABASE")}
        for database in names:
            if database in existing:
                server.execute(f"DROP DATABASE [{database}]")


@pytest.fixture(scope="session")
def wheel(tmp_path_factory: pytest.TempPathFactory) -> pathlib.Path:
    """The client's wheel, built from this checkout, which the guide's `pip install mnemic` installs."""
    uv = shutil.which("uv")
    assert uv is not None, "The guide test builds the client's wheel with uv, which is not on the PATH."
    out = tmp_path_factory.mktemp("wheel")
    result = subprocess.run(
        [uv, "build", "--wheel", "--out-dir", str(out)],
        cwd=_PROJECT,
        capture_output=True,
        text=True,
        timeout=_TIMEOUT,
        check=False,
    )
    assert result.returncode == 0, f"uv build failed:\n{result.stdout}\n{result.stderr}"
    (built,) = out.glob("mnemic-*.whl")
    return built


@pytest.fixture(scope="session")
def constraints(tmp_path_factory: pytest.TempPathFactory) -> pathlib.Path:
    """The version and the hashes `uv.lock` holds of each package, which every `pip install` of the guide is held to."""
    uv = shutil.which("uv")
    assert uv is not None, "The guide test reads uv.lock with uv, which is not on the PATH."
    out = tmp_path_factory.mktemp("constraints") / "constraints.txt"
    command = [uv, "export", "--frozen", "--all-groups", "--all-extras", "--no-emit-project", "--output-file", str(out)]
    result = subprocess.run(command, cwd=_PROJECT, capture_output=True, text=True, timeout=_TIMEOUT, check=False)
    assert result.returncode == 0, f"uv export failed:\n{result.stdout}\n{result.stderr}"
    return out


def _own_environment() -> dict[str, str]:
    """The test's own environment without a reader's `MNEMIC_URL` and `MNEMIC_TLS_FINGERPRINT`, which a program and the
    generator would read in place of what the test gives them, and without the variables that would point an
    interpreter at the test's own environment rather than the project's."""
    unset = {"MNEMIC_URL", "MNEMIC_TLS_FINGERPRINT", "VIRTUAL_ENV", "PYTHONPATH", "PYTHONHOME", "PYTHONSTARTUP"}
    return {name: value for name, value in os.environ.items() if name.upper() not in unset}


def _quickstart_credentials(quickstart: pathlib.Path) -> tuple[str, str]:
    """The user and password of the URL the quickstart writes for its server, which a guide's `export` lines may give
    to a program as the quickstart's server takes them."""
    assert quickstart.is_file(), f"{quickstart} is missing"
    for block in _blocks("quickstart.md", _read(quickstart), strict=False):
        found = _QUICKSTART_URL.search(block.code) if block.language in _SHELLS else None
        if found is not None:
            return urllib.parse.unquote(found["user"]), urllib.parse.unquote(found["password"])
    _fault("quickstart.md: no shell block writes the URL of the quickstart's server with its user and password")


class _Project:
    """The reader's project: its folder, its database, the virtual environment a page made, the wheel that
    `pip install mnemic` installs, the constraints every other install is held to, and the variables
    the guide's `export` lines set."""

    def __init__(
        self,
        folder: pathlib.Path,
        servers: _Servers,
        wheel: pathlib.Path | None,
        quickstart: tuple[str, str],
        constraints: pathlib.Path | None = None,
    ) -> None:
        self.folder = folder
        self.database = unique_name("guide")
        self.servers = servers
        self.wheel = wheel
        self.constraints = constraints
        self.environment: pathlib.Path | None = None
        self.installed = False
        self.runs = 0
        """The programs and commands that ran."""
        self.exported: dict[str, str] = {}
        self.made: list[str] | None = None
        """What the README made, or the last migration since, which every other program leaves as it found it."""
        parts = urllib.parse.urlsplit(servers.secure)
        server = (urllib.parse.unquote(parts.username or ""), urllib.parse.unquote(parts.password or ""))
        self.substitutes = dict(zip(quickstart, server, strict=True))
        """The quickstart server's user and password, by the TLS server's that an `export` gives in their place."""

    def python(self) -> str:
        """The interpreter programs run with: the project environment's, or this one before a page made it."""
        if self.environment is None:
            return sys.executable
        if os.name == "nt":
            return str(self.environment / "Scripts" / "python.exe")
        return str(self.environment / "bin" / "python")

    def command(self, name: str) -> str:
        """A command beside the interpreter programs run with."""
        folder = pathlib.Path(self.python()).parent
        found = shutil.which(name, path=str(folder))
        assert found is not None, f"{name} is missing from {folder}"
        return found

    def export(self, where: str, assignment: str) -> None:
        """Sets the variable an `export NAME=value` line names, the TLS server's user or password for the
        quickstart's."""
        parsed = _ASSIGNMENT.fullmatch(assignment)
        if parsed is None:
            _fault(f"{where}: export {assignment} sets no variable the guide test reads")
        if parsed["name"] in {"MNEMIC_URL", "MNEMIC_TLS_FINGERPRINT"}:
            _fault(f"{where}: the page sets {parsed['name']}, which the quickstart sets and the guide test gives")
        self.exported[parsed["name"]] = self.substitutes.get(parsed["value"], parsed["value"])

    def variables(self) -> dict[str, str]:
        """What every program and command gets: the test's own environment, the variables the guide's `export` lines
        set, and `MNEMIC_URL`."""
        return {
            **_own_environment(),
            "PYTHONIOENCODING": "utf-8",
            **self.exported,
            "MNEMIC_URL": self.servers.mnemic_url(self.database),
        }

    def run(self, arguments: list[str]) -> subprocess.CompletedProcess[bytes]:
        return subprocess.run(
            arguments, cwd=self.folder, capture_output=True, timeout=_TIMEOUT, check=False, env=self.variables()
        )


def _write_file(folder: pathlib.Path, block: _Block, page: str) -> None:
    """Writes a titled block into the project folder, at the path its title names."""
    path = pathlib.PurePosixPath(block.title)
    if path.is_absolute() or ".." in path.parts:
        _fault(f"{page}:{block.line}: the title {block.title} names a file outside the project")
    target = folder.joinpath(*path.parts)
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(block.code, encoding="utf-8", newline="\n")


def _runs_here(code: str) -> bool:
    """Whether this interpreter can run an example: a t-string example needs Python 3.14."""
    try:
        compile(code, "<example>", "exec")
    except SyntaxError:
        if _TEMPLATE_STRINGS:
            raise
        return False
    return True


def _check_program(page: str, block: _Block) -> None:
    """Fails a program that connects to a URL written into it, which a reader's `MNEMIC_URL` would never reach."""
    for line, url in _literal_connections(block.code):
        _fault(f"{page}:{block.line + line}: the program connects to {url}, written into it: read MNEMIC_URL instead")


def _pip(project: _Project, where: str, arguments: list[str]) -> None:
    """Installs into the project's environment what a `pip install` line names: the local wheel for `mnemic`, and any
    other package at the version and by the hashes `uv.lock` holds, since pip refuses one the lock does not pin."""
    if project.environment is None:
        _fault(f"{where}: pip install runs before the guide made its virtual environment")
    if project.wheel is None:
        _fault(f"{where}: pip install runs in a guide the test gave no wheel")
    assert project.constraints is not None
    requirements = []
    for argument in arguments:
        requirement = _REQUIREMENT.fullmatch(argument)
        if requirement is not None and requirement["name"] == "mnemic" and not requirement["rest"]:
            digest = hashlib.sha256(project.wheel.read_bytes()).hexdigest()
            requirements.append(
                f"mnemic{requirement['extras'] or ''} @ {project.wheel.as_uri()} --hash=sha256:{digest}"
            )
            project.installed = True
        else:
            requirements.append(argument)
    named = project.constraints.with_name("requirements.txt")
    named.write_text("\n".join(requirements) + "\n", encoding="utf-8")
    install = [
        "install",
        "--disable-pip-version-check",
        "--constraint",
        str(project.constraints),
        "--requirement",
        str(named),
    ]
    result = project.run([project.python(), "-m", "pip", *install])
    assert result.returncode == 0, f"{where}: pip install failed:\n{_text(result.stdout + result.stderr)}"


_RUNS: Final = {_AGAIN: "the second time the guide ran", _ALONE: "on a database only the README made"}
"""How a failure names the run it happened in, when that is not the first."""


def _when(part: str) -> str:
    """How a failure names the run it happened in, before what failed."""
    return f"{_RUNS[part]}, " if part in _RUNS else ""


def _where(page: str, line: int, part: str) -> str:
    """A failure's page and line, and the run it happened in when that is not the first."""
    return f"{page}:{line}" + (f" ({_RUNS[part]})" if part in _RUNS else "")


def _commands(code: str) -> list[tuple[int, str]]:
    """A shell block's commands, each with the offset of the line it begins on: a line that ends in a backslash goes
    on on the next, as a shell continues it, the backslash and the line break read as one space."""
    commands: list[tuple[int, str]] = []
    begun: tuple[int, str] | None = None
    for offset, raw in enumerate(code.split("\n")):
        start, line = (offset, raw.strip()) if begun is None else (begun[0], f"{begun[1]} {raw.strip()}")
        if line.endswith("\\"):
            begun = (start, line[:-1].rstrip())
            continue
        begun = None
        commands.append((start, line))
    if begun is not None:
        commands.append(begun)
    return commands


def _again(project: _Project, where: str, arguments: list[str], code: str, part: str) -> None:
    """A program that begins a migration runs once on a database, so it runs again right after its first run there,
    and must then fail with SCHEMA_LEVEL_MISMATCH, as its section says (STYLE.md rules 11 and 18). The runs that
    never run a migration twice on one database skip it: the second run, which leaves the migrating sections out,
    and the run on a database only the README made, whose README program the first run already ran twice."""
    if _MIGRATION not in code or part not in {_FIRST, _LAST}:
        return
    result = project.run(arguments)
    project.runs += 1
    if result.returncode == 0 or _MISMATCH not in _text(result.stderr):
        _fault(
            f"{where}: the program begins a migration and ran a second time without failing with {_MISMATCH},"
            f" which a migration that runs once must:\n{_text(result.stdout)}\n{_text(result.stderr)}"
        )


def _run_shell(project: _Project, page: str, block: _Block, part: str) -> str | None:
    """Runs a shell block's commands as a reader's terminal would. What its programs and commands printed, or None
    when the block ran none, as a block that only installs or sets a variable. After the first run, the lines that
    set the project up run no more."""
    printed: list[str] = []
    for offset, line in _commands(block.code):
        where = _where(page, block.line + 1 + offset, part)
        if not line or line.startswith("#") or line in _ACTIVATIONS:
            continue
        words = shlex.split(line)
        setup = words == ["python", "-m", "venv", ".venv"] or words[:2] == ["pip", "install"]
        if setup and part in _SETUP:
            continue
        if words == ["python", "-m", "venv", ".venv"]:
            environment = project.folder / ".venv"
            subprocess.run([sys.executable, "-m", "venv", str(environment)], timeout=_TIMEOUT, check=True)
            project.environment = environment
        elif words[:2] == ["pip", "install"]:
            _pip(project, where, words[2:])
        elif words[0] == "openssl":
            _fault(
                f"{where}: openssl, which Windows does not ship, is no command every reader of the guide has: make the"
                " certificate in a program, with what pip installs"
            )
        elif words[0] == "export" and len(words) == 2:
            project.export(where, words[1])
        elif (run := _RUN.fullmatch(line)) is not None:
            program = project.folder / run.group(1)
            if not program.is_file():
                _fault(f"{where}: {line} runs a file no block before it wrote")
            result = project.run([project.python(), run.group(1)])
            assert result.returncode == 0, f"{where}: {line}\n{_text(result.stdout)}\n{_text(result.stderr)}"
            printed.append(_text(result.stdout))
            project.runs += 1
            _again(project, where, [project.python(), run.group(1)], program.read_text(encoding="utf-8"), part)
        elif words[0] == "mnemic-codegen":
            if any(word == "--url" or word.startswith("--url=") for word in words):
                _fault(f"{where}: the command is given --url: let it read MNEMIC_URL")
            result = project.run([project.command("mnemic-codegen"), *words[1:]])
            assert result.returncode == 0, f"{where}: {line}\n{_text(result.stderr)}"
            printed.append(_text(result.stdout))
            project.runs += 1
        else:
            _fault(f"{where}: {line!r} is a command the guide test does not run: mark its block no-run")
    return "".join(printed) if printed else None


def _run_program(project: _Project, page: str, index: int, block: _Block, part: str) -> str:
    """Runs an untitled `python` block as a program of its own; what it printed."""
    file = project.folder / f"example_{page.removesuffix('.md').replace('-', '_')}_{index}.py"
    file.write_text(block.code, encoding="utf-8", newline="\n")
    result = project.run([project.python(), file.name])
    stdout, stderr = _text(result.stdout), _text(result.stderr)
    where = _where(page, block.line, part)
    assert result.returncode == 0, f"{where}:\n{block.code}\n{stdout}\n{stderr}"
    if "print(" in block.code:
        assert stdout.strip(), f"{where}: the example printed nothing"
    project.runs += 1
    _again(project, where, [project.python(), file.name], block.code, part)
    return stdout


def _state(url: str) -> list[str]:
    """What a program after the README leaves as it found it, as lines of text: each collection as `DESCRIBE
    COLLECTION` gives it, without its identifier and its counts, its rows without their `Meta`, which every write that
    puts a row back changes, and the enums. A temporal collection's rows are its versions valid now or later, each with
    its `Meta`'s `ValidFrom` and `ValidTo`: its past is history no program can take back, while a version scheduled for
    later is one it can cancel, and a program that cuts or extends a current version's validity changes them."""
    lines: list[str] = []
    with mnemic.connect(url) as database:
        names = sorted(row["Name"] for row in database.query("FROM [Mnemic].[Collections] SELECT [Name]"))
        for name in names:
            if name.startswith("[Mnemic]."):
                continue
            (described,) = database.query(f"DESCRIBE COLLECTION {name}")
            fields = {
                column: value
                for column, value in described.as_dict().items()
                if column not in {"CollectionId", "DocumentCount", "NextAutoIncrementId"}
            }
            lines.append(f"{name} {fields!r}")
            read = f"FROM {name}"
            if fields.get("IsTemporal"):
                read += (
                    " IN BETWEEN NOW AND '9999-12-31T23:59:59.9999999Z'"
                    " SELECT *, [Meta].[ValidFrom] AS [VersionValidFrom], [Meta].[ValidTo] AS [VersionValidTo]"
                )
            rows = []
            for row in database.query(read):
                values = ", ".join(
                    f"{column}: {value!r}" for column, value in row.as_dict().items() if column != "Meta"
                )
                rows.append(f"{name} row {{{values}}}")
            lines.extend(sorted(rows))
        enums = []
        for row in database.query("FROM [Mnemic].[Enums]"):
            values = ", ".join(f"{column}: {value!r}" for column, value in row.as_dict().items() if column != "Id")
            enums.append(f"enum {{{values}}}")
        lines.extend(sorted(enums))
    return lines


def _difference(made: list[str], now: list[str]) -> str:
    """The lines two states hold a different number of times: `- ` and a line the README's state holds more often,
    `+ ` and one the state after the program holds more often."""
    counts: dict[str, int] = {}
    for line in made:
        counts[line] = counts.get(line, 0) + 1
    for line in now:
        counts[line] = counts.get(line, 0) - 1
    marked = [("- " if count > 0 else "+ ") + line for line, count in sorted(counts.items()) for _ in range(abs(count))]
    return "\n".join(marked)


def _check_restored(project: _Project, page: str, block: _Block, part: str) -> None:
    """After a program of a page after the README, the database is what the README made, so a program that changes it
    puts back what it changed (STYLE.md rule 18). A program that begins a migration, which only the closing section
    may run, leaves the state the blocks after it find, and the closing section's own run is not held to it."""
    if project.made is None or page == "README.md" or part == _LAST:
        return
    now = _state(project.servers.mnemic_url(project.database))
    if _MIGRATION in block.code:
        project.made = now
    elif now != project.made:
        _fault(
            f"{_where(page, block.line, part)}: the program leaves the sample database other than the README made it,"
            f" and a program puts back what it changed (STYLE.md rule 18):\n{_difference(project.made, now)}"
        )


def _unshown(page: str, line: int) -> NoReturn:
    kind = "every program of the README" if page == "README.md" else "a page's lead example"
    _fault(f"{page}:{line}: no output block shows what this block printed, which {kind} needs")


def _part(page: str, sections: list[list[tuple[int, _Block]]], part: str) -> list[int]:
    """The sections of a page that a run of it runs: the first time and on a database only the README made every
    section but the closing one, the second time every section but one that migrates, and last the closing section
    alone."""
    chosen = []
    for number, (section, closing) in enumerate(zip(sections, _held(page, sections), strict=True)):
        runs = {_FIRST: not closing, _AGAIN: _migrates(section) is None, _ALONE: not closing, _LAST: closing}
        if runs[part]:
            chosen.append(number)
    return chosen


def _says_what_runs_again(page: str, sections: list[list[tuple[int, _Block]]], texts: list[str]) -> None:
    """A section whose program begins a migration says what that program fails with when it runs again, and links
    the code (STYLE.md rules 11 and 18)."""
    for section, text in zip(sections, texts, strict=True):
        line = _migrates(section)
        if line is not None and _MISMATCH_LINK not in text:
            _fault(
                f"{page}:{line}: the program begins a migration, which runs once, and its section does not say what"
                f" running it again fails with: [`{_MISMATCH}`](../../MqlReference/{_MISMATCH_LINK})"
                " (STYLE.md rules 11 and 18)"
            )


def _run_page(guide: pathlib.Path, page: str, project: _Project, part: str = _FIRST) -> None:
    """Runs one page's blocks in order in the project, the blocks its part names. Every program and command of the
    README is followed by an output block, and so is the first of every other page, each time it runs."""
    assert (guide / page).is_file(), f"{page} is missing from {guide}"
    text = _read(guide / page)
    sections = _sections(page, text)
    chosen = _part(page, sections, part)
    if part in {_FIRST, _LAST}:
        texts = _section_texts(text)
        _says_what_runs_again(page, [sections[n] for n in chosen], [texts[n] for n in chosen])
    blocks = [entry for number in chosen for entry in sections[number]]
    # What the block that ran last printed, which an output block shows: None when it could not run here. last is the
    # line of that block, and pending the line of a block whose output block has not come yet and must.
    printed: str | None = None
    last, ran = 0, 0
    pending: int | None = None
    for index, block in blocks:
        if block.output:
            if last == 0:
                _fault(f"{page}:{block.line}: an output block before any program on the page")
            if printed is not None and not _printed_as(block.code, printed):
                text = f"--- the block\n{block.code}--- printed\n{printed}"
                _fault(
                    f"{page}:{block.line}: {_when(part)}the output block is not what the block on line {last}"
                    f" printed:\n{text}"
                )
            pending = None
            continue
        if block.no_run:
            continue
        if block.title:
            if block.language == "python":
                _check_program(page, block)
            _write_file(project.folder, block, page)
            continue
        if block.language in _SHOWN or block.language in _TWINS:
            continue
        if block.language in _SHELLS:
            result = _run_shell(project, page, block, part)
            if result is None:
                continue
            printed = result
        elif block.code.startswith("# Generated by mnemic-codegen"):
            written = (project.folder / _GENERATED).read_text(encoding="utf-8").split("\n")
            assert _HEADER.match(written[0]), written[0]
            assert written[1:] == block.code.split("\n")[1:], f"{_where(page, block.line, part)}: the generated module"
            continue
        elif not _runs_here(block.code):
            printed = None
        else:
            _check_program(page, block)
            printed = _run_program(project, page, index, block, part)
        _check_restored(project, page, block, part)
        if pending is not None:
            _unshown(page, pending)
        last, ran = block.line, ran + 1
        if page == "README.md" or (ran == 1 and part != _LAST):
            pending = block.line
    if pending is not None:
        _unshown(page, pending)
    if part == _FIRST:
        assert ran > 0, f"{page} has no examples that ran"


def _walk(
    guide: pathlib.Path, project: _Project, created: list[str], after_readme: Callable[[], None] = lambda: None
) -> None:
    """Runs a guide as readers follow it: the README, then each page in the list's order, then every page a second
    time. Then each page after the README on a database of its own, which only the README made, as a reader who
    comes to it from the README and no other page runs it, and with no variable another page's `export` set. Then
    the closing section last, on the guide's database."""
    pages = _pages(guide)
    _run_page(guide, pages[0], project)
    after_readme()
    project.made = _state(project.servers.mnemic_url(project.database))
    for page in pages[1:]:
        _run_page(guide, page, project)
    for page in pages:
        _run_page(guide, page, project, _AGAIN)
    database, exported, made = project.database, project.exported, project.made
    for page in pages[1:]:
        project.database, project.exported, project.made = unique_name("guide"), {}, None
        created.append(project.database)
        _run_page(guide, pages[0], project, _ALONE)
        project.made = _state(project.servers.mnemic_url(project.database))
        _run_page(guide, page, project, _ALONE)
        project.servers.drop(project.database)
    project.database, project.exported, project.made = database, exported, made
    for page in pages:
        _run_page(guide, page, project, _LAST)


def _run_guide(
    guide: pathlib.Path, servers: _Servers, created: list[str], folder: pathlib.Path, sampled: bool = False
) -> _Project:
    """Runs a guide of the harness's own fixtures, in one project folder, on one database the README's first connection
    creates; the project it ran. A guide `sampled` holds its README to the fixtures' sample database,
    `guide_fixtures/manual/MqlReference/sample-database.md`, as the guide's own run holds the README to the manual's."""
    manual = FIXTURES / "manual"
    project = _Project(folder, servers, None, _quickstart_credentials(manual / "quickstart.md"))
    created.append(project.database)

    def readme_made_the_sample() -> None:
        if sampled:
            _readme_made_the_sample(project, manual, servers, created)

    _walk(guide, project, created, readme_made_the_sample)
    return project


def _readme_made_the_sample(project: _Project, manual: pathlib.Path, servers: _Servers, created: list[str]) -> None:
    """Fails unless the README's database holds the catalog the manual's `sample-database.md` makes."""
    ours = _catalog(servers.mnemic_url(project.database))
    differences = _catalog_differences(ours, _sample_catalog(manual, servers, created))
    if differences:
        lines = "\n".join(differences)
        _fault(f"README.md: the collections differ from MqlReference/sample-database.md's:\n{lines}")


def _statements(script: str) -> list[str]:
    """A script's statements, cut at each `;` outside a string, a name and a comment, as MQL reads them."""
    places = scan(script)
    statements, start = [], 0
    for at, character in enumerate(script):
        if character == ";" and places.place_at(at) is None:
            statements.append(script[start:at].strip())
            start = at + 1
    statements.append(script[start:].strip())
    return [statement for statement in statements if statement]


_Catalog = dict[str, dict[Any, dict[str, Any]]]
"""A catalog: for each kind, collection, enum and index, each object's description by its name."""


def _catalog(url: str) -> _Catalog:
    """A database's catalog: each collection as `DESCRIBE COLLECTION` gives it, each enum and each index, without
    the identifiers the server numbers, the documents a collection holds and the page an index's root is on."""

    def without(row: mnemic.Row, *names: str) -> dict[str, Any]:
        return {name: value for name, value in row.as_dict().items() if name not in names}

    with mnemic.connect(url) as database:
        names = sorted(row["Name"] for row in database.query("FROM [Mnemic].[Collections] SELECT [Name]"))
        collections = {}
        for name in names:
            (row,) = database.query(f"DESCRIBE COLLECTION {name}")
            collections[name] = without(row, "CollectionId", "DocumentCount")
        enums = {row["Name"]: without(row, "Id") for row in database.query("FROM [Mnemic].[Enums]")}
        indexes = {
            (row["CollectionName"], row["IndexName"]): without(row, "RootPageId")
            for row in database.query("FROM [Mnemic].[Indexes]")
        }
    return {"collection": collections, "enum": enums, "index": indexes}


def _catalog_differences(guide: _Catalog, sample: _Catalog) -> list[str]:
    """Where the README's catalog differs from the sample database's."""
    differences = []
    for kind, ours in guide.items():
        theirs = sample[kind]
        for name in sorted(set(ours) | set(theirs), key=str):
            if name not in theirs:
                differences.append(f"the README creates the {kind} {name}, which the sample database lacks")
            elif name not in ours:
                differences.append(f"the README lacks the sample database's {kind} {name}")
            elif ours[name] != theirs[name]:
                differences.append(f"the {kind} {name} differs:\n  README: {ours[name]}\n  sample: {theirs[name]}")
    return differences


def _sample_catalog(manual: pathlib.Path, servers: _Servers, created: list[str]) -> _Catalog:
    """The catalog `sample-database.md`'s setup script creates, with its data, run in a database of its own. The data
    runs too, as the README's does, since `[Mnemic].[Indexes]` lists a collection's primary-key index only once the
    collection held a document or has another index."""
    page = manual / "MqlReference" / "sample-database.md"
    assert page.is_file(), f"{page} is missing: the guide's collections are compared with its setup script"
    text = _read(page)
    scripts = []
    for heading in ("The setup script", "The data"):
        blocks = [block.code for block in _blocks(page.name, _section(text, heading)) if block.language == "sql"]
        assert len(blocks) == 1, f"{page}: ## {heading} holds one sql block"
        scripts.append(blocks[0])
    database = unique_name("guide_sample")
    created.append(database)
    with mnemic.connect(servers.mnemic_url(database)) as connection:
        for script in scripts:
            for statement in _statements(script):
                connection.execute(statement)
    return _catalog(servers.mnemic_url(database))


def _check_install(guide: pathlib.Path) -> None:
    """The README installs the client as the test mirrors it: its first `## Install` block is `pip install mnemic`
    alone, and a later block of the section makes the project's virtual environment and installs the client into it."""
    blocks = _blocks("README.md", _section(_read(guide / "README.md"), "Install"))
    if not blocks or blocks[0].language not in _SHELLS or blocks[0].code.strip() != _INSTALL:
        _fault(f"README.md: the first block under ## Install is not the install command alone, {_INSTALL}")
    lines = {
        line.strip()
        for block in blocks[1:]
        if block.language in _SHELLS and not block.no_run
        for line in block.code.split("\n")
    }
    for command in ("python -m venv .venv", _INSTALL):
        if command not in lines:
            _fault(f"README.md: ## Install does not run {command}, which the guide test mirrors")


def _sets_mnemic_url(quickstart: pathlib.Path) -> None:
    """The quickstart sets `MNEMIC_URL`, the variable every program of the guide reads, in bash and in PowerShell."""
    assert quickstart.is_file(), f"{quickstart} is missing"
    blocks = _blocks("quickstart.md", _read(quickstart), strict=False)
    shells = [line.strip() for block in blocks if block.language in _SHELLS for line in block.code.split("\n")]
    twins = [line.strip() for block in blocks if block.language in _TWINS for line in block.code.split("\n")]
    if not any(re.match(r"(?:export )?MNEMIC_URL=\S", line) for line in shells):
        _fault("quickstart.md: no shell block sets MNEMIC_URL, which every program of the guide reads")
    if not any(re.match(r"\$env:MNEMIC_URL\s*=\s*\S", line) for line in twins):
        _fault("quickstart.md: no PowerShell block sets $env:MNEMIC_URL, which every program of the guide reads")


def test_the_readme_lists_every_page() -> None:
    _pages(GUIDE)


def test_the_readme_installs_the_client_as_the_test_does() -> None:
    _check_install(GUIDE)


def test_the_quickstart_sets_the_url_the_guide_reads() -> None:
    _sets_mnemic_url(MANUAL / "quickstart.md")


def test_the_guide_runs_as_written(
    servers: _Servers, created: list[str], tmp_path: pathlib.Path, wheel: pathlib.Path, constraints: pathlib.Path
) -> None:
    """The README on a database that does not exist yet, its catalog then the sample database's, and every page after
    it in the list's order on the same database, in the project and the environment the README made; then the whole
    guide a second time, and the closing section of the code generation page last."""
    project = _Project(tmp_path, servers, wheel, _quickstart_credentials(MANUAL / "quickstart.md"), constraints)
    created.append(project.database)

    def readme_made_the_sample() -> None:
        if project.environment is None or not project.installed:
            _fault("README.md: the README made no virtual environment with the client installed in it")
        _readme_made_the_sample(project, MANUAL, servers, created)

    _walk(GUIDE, project, created, readme_made_the_sample)


def test_the_harness_runs_a_guide_that_uses_every_mechanism(
    servers: _Servers, created: list[str], tmp_path: pathlib.Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # A reader's own settings, which neither a program nor the generator gets: the generator refuses a fingerprint of
    # other bytes beside the URL's, and the URL names no server.
    monkeypatch.setenv("MNEMIC_URL", "tcp://reader:reader-password@reader.invalid:5150/theirs")
    monkeypatch.setenv("MNEMIC_TLS_FINGERPRINT", "00" * 32)
    project = _run_guide(FIXTURES / "passes", servers, created, tmp_path)
    assert (tmp_path / "pyproject.toml").is_file()
    # Eight programs and commands the first time, the migration's second attempt among them; six the second time,
    # which runs no migration again; the README's five and one of the page's for each of the two pages run on a
    # database only the README made; and the closing section's three last, its migration's second attempt among them.
    assert project.runs == 29


_SAMPLED_FIXTURES: Final = frozenset({"catalog-differs"})
"""The fixtures whose README the harness holds to the fixtures' sample database, as it holds the guide's README to the
manual's."""


@pytest.mark.parametrize(
    ("fixture", "failure"),
    [
        pytest.param(
            "unknown-fence",
            "README.md:11: the fence's first word, 'golang', names no language the guide test reads",
            id="unknown-fence",
        ),
        pytest.param(
            "output-mismatch",
            "README.md:12: the output block is not what the block on line 5 printed",
            id="output-mismatch",
        ),
        pytest.param(
            "unlisted-page", 'stray.md:1: README.md\'s "## Pages" list does not link this page', id="unlisted-page"
        ),
        pytest.param(
            "missing-page", 'README.md:7: the "## Pages" list links absent.md, which is missing from', id="missing-page"
        ),
        pytest.param(
            "literal-url",
            "README.md:8: the program connects to tcps://app:app-password@db.example.com:5150/shop, written into it",
            id="literal-url",
        ),
        pytest.param(
            "missing-output",
            "README.md:13: no output block shows what this block printed, which every program of the README needs",
            id="missing-output",
        ),
        pytest.param(
            "missing-lead-output",
            "listed.md:3: no output block shows what this block printed, which a page's lead example needs",
            id="missing-lead-output",
        ),
        pytest.param(
            "unknown-command",
            "README.md:6: 'npm install' is a command the guide test does not run: mark its block no-run",
            id="unknown-command",
        ),
        pytest.param(
            "codegen-url", "README.md:4: the command is given --url: let it read MNEMIC_URL", id="codegen-url"
        ),
        pytest.param(
            "runs-twice",
            "counted.md:13: the second time the guide ran, the output block is not what the block on line 3 printed",
            id="runs-twice",
        ),
        pytest.param(
            "migration-elsewhere",
            "listed.md:3: the block runs a migration, which a page after the README runs only in the closing section"
            " of codegen.md (STYLE.md rule 15)",
            id="migration-elsewhere",
        ),
        pytest.param(
            "migration-not-closing",
            "codegen.md:35: the block runs after the migration on line 15, which only the page's closing section"
            " runs (STYLE.md rule 15)",
            id="migration-not-closing",
        ),
        pytest.param(
            "reads-another-page",
            "reads.md:11: on a database only the README made, the output block is not what the block on line 3 printed",
            id="reads-another-page",
        ),
        pytest.param(
            "cuts-validity",
            "cuts.md:5: the program leaves the sample database other than the README made it",
            id="cuts-validity",
        ),
        pytest.param(
            "catalog-differs",
            "README.md: the collections differ from MqlReference/sample-database.md's",
            id="catalog-differs",
        ),
        pytest.param(
            "openssl",
            "README.md:4: openssl, which Windows does not ship, is no command every reader of the guide has",
            id="openssl",
        ),
        pytest.param(
            "leaves-change",
            "changes.md:3: the program leaves the sample database other than the README made it",
            id="leaves-change",
        ),
        pytest.param(
            "migration-runs-twice",
            "README.md:5: the program begins a migration and ran a second time without failing with"
            " SCHEMA_LEVEL_MISMATCH",
            id="migration-runs-twice",
        ),
        pytest.param(
            "migration-unnamed",
            "README.md:5: the program begins a migration, which runs once, and its section does not say what"
            " running it again fails with",
            id="migration-unnamed",
        ),
    ],
)
def test_the_harness_fails_a_guide_with_a_fault(
    fixture: str, failure: str, servers: _Servers, created: list[str], tmp_path: pathlib.Path
) -> None:
    with pytest.raises(AssertionError, match=re.escape(failure)) as caught:
        _run_guide(FIXTURES / fixture, servers, created, tmp_path, sampled=fixture in _SAMPLED_FIXTURES)
    print(f"{fixture} fails as it should: {str(caught.value).splitlines()[0]}")


_WRITTEN_URL: Final = "tcps://app:app-password@db.example.com:5150/shop"


@pytest.mark.parametrize(
    ("program", "found"),
    [
        pytest.param(f'mnemic.connect("{_WRITTEN_URL}")', True, id="literal"),
        pytest.param(f'url = "{_WRITTEN_URL}"\nmnemic.ConnectionPool(url)', True, id="through-a-name"),
        pytest.param(f'mnemic.connect(os.environ.get("MNEMIC_URL", "{_WRITTEN_URL}"))', True, id="environment-default"),
        pytest.param('mnemic.connect(f"tcps://app:pw@{host}:5150/shop")', True, id="f-string"),
        pytest.param('mnemic.connect("tcps://app:pw@" + host + ":5150/shop")', True, id="concatenation"),
        pytest.param(f'url = "{_WRITTEN_URL}"\nurl = other\nmnemic.connect(url)', True, id="assigned-twice"),
        pytest.param('mnemic.connect("tcps://db.example.com:5150/shop?fingerprint=12")', False, id="only-parsed"),
        pytest.param(
            'bad = "tcps://db.example.com:5150/shop" + "?fingerprint=12"\nmnemic.connect(bad)',
            False,
            id="only-parsed-through-a-name",
        ),
        pytest.param('mnemic.connect(os.environ["MNEMIC_URL"])', False, id="environment"),
        pytest.param(
            'url, _, fingerprint = os.environ["MNEMIC_URL"].partition("?fingerprint=")\nmnemic.connect(url)',
            False,
            id="environment-split",
        ),
    ],
)
def test_the_literal_url_check_finds_a_url_written_into_a_connection(program: str, found: bool) -> None:
    """A URL only constants make, which the client refuses before any socket opens, is only parsed; a URL written
    into any other connecting expression, beside a variable or a fallback, connects to what the program wrote."""
    assert bool(_literal_connections(program)) is found, _literal_connections(program)


_INSTALLS: Final = "```shell\npip install mnemic\n```\n\n```bash\npython -m venv .venv\npip install mnemic\n```\n"


@pytest.mark.parametrize(
    ("section", "failure"),
    [
        pytest.param(_INSTALLS, None, id="installs"),
        pytest.param(
            "```bash\npython -m venv .venv\npip install mnemic\n```\n",
            "the first block under ## Install is not the install command alone",
            id="environment-first",
        ),
        pytest.param(
            "```shell\npip install mnemic\n```\n",
            "## Install does not run python -m venv .venv",
            id="no-environment",
        ),
    ],
)
def test_the_install_check_holds_the_readme_to_what_the_test_mirrors(
    section: str, failure: str | None, tmp_path: pathlib.Path
) -> None:
    (tmp_path / "README.md").write_text(f"# A guide\n\n## Install\n\n{section}\n## Pages\n", encoding="utf-8")
    if failure is None:
        _check_install(tmp_path)
    else:
        with pytest.raises(AssertionError, match=re.escape(failure)):
            _check_install(tmp_path)


@pytest.mark.parametrize(
    ("page", "failure"),
    [
        pytest.param("quickstart.md", None, id="both-shells"),
        pytest.param("quickstart-bash-only.md", "no PowerShell block sets $env:MNEMIC_URL", id="bash-only"),
        pytest.param("quickstart-without-url.md", "no shell block sets MNEMIC_URL", id="neither"),
    ],
)
def test_the_quickstart_check_finds_the_variable(page: str, failure: str | None) -> None:
    if failure is None:
        _sets_mnemic_url(FIXTURES / "manual" / page)
    else:
        with pytest.raises(AssertionError, match=re.escape(failure)):
            _sets_mnemic_url(FIXTURES / "manual" / page)


def test_the_catalog_check_finds_what_the_readme_adds_and_changes(servers: _Servers, created: list[str]) -> None:
    sample = _sample_catalog(FIXTURES / "manual", servers, created)
    assert _catalog_differences(sample, sample) == []
    database = unique_name("guide_other")
    created.append(database)
    with mnemic.connect(servers.mnemic_url(database)) as connection:
        connection.execute("BEGIN MIGRATION 0")
        connection.execute("CREATE COLLECTION [Shop].[Products] WITH SCHEMA ([Sku] STRING PRIMARY KEY)")
        connection.execute("CREATE COLLECTION [Shop].[Extra] WITH SCHEMA ([Id] INT32 PRIMARY KEY)")
        connection.execute("COMMIT MIGRATION")
    differences = _catalog_differences(_catalog(servers.mnemic_url(database)), sample)
    assert any("the README creates the collection [Shop].[Extra]" in d for d in differences), differences
    assert any("the collection [Shop].[Products] differs" in d for d in differences), differences


def _bash() -> str:
    """The bash the walker runs a page's blocks in: Git Bash beside git on Windows, and the PATH's elsewhere."""
    if os.name != "nt":
        found = shutil.which("bash")
        assert found is not None, "The output grammar's matrix runs the walker's fixture page in bash."
        return found
    git = shutil.which("git")
    assert git is not None, "The output grammar's matrix runs the walker's fixture page in Git Bash, beside git."
    for root in pathlib.Path(git).resolve().parents:
        if (root / "bin" / "bash.exe").is_file() and (root / "usr").is_dir():
            return str(root / "bin" / "bash.exe")
    _fault(f"The output grammar's matrix finds no Git Bash beside {git}.")


_PLACEHOLDERS_PAGE: Final = pathlib.PurePosixPath(".tooling/walkthrough/fixtures/pages/placeholders.md")
_CARRIAGE_PAGE: Final = (
    "# A carriage return inside a line of the page\n\n"
    "## The same carriage return\n\n```bash\nprintf 'carriage before\\rcarriage after\\n'\n```\n\n"
    "It prints:\n\n```text\ncarriage before\rcarriage after\n```\n\n"
    "## A line feed where the page has a carriage return\n\n```bash\nprintf 'line before\\nline after\\n'\n```\n\n"
    "It prints:\n\n```text\nline before\rline after\n```\n"
)
"""The page the walker's fixture test writes for itself, with a carriage return inside a line of the page, which a
file kept in a repository could lose to an editor or to git."""


def _grammar_cases() -> list[Any]:
    """Each section of the walker's placeholders page and of the carriage-return page, and whether its output block
    matches what its bash block prints: the first of each does, and each other section is a line the grammar
    refuses."""
    path = MANUAL / _PLACEHOLDERS_PAGE
    headings = re.findall(r"^## (.+)$", _read(path), re.MULTILINE) if path.is_file() else ["Every form"]
    cases = [pytest.param("placeholders", heading, heading == headings[0], id=heading) for heading in headings]
    for heading, matches in (
        ("The same carriage return", True),
        ("A line feed where the page has a carriage return", False),
    ):
        cases.append(pytest.param("carriage", heading, matches, id=heading))
    return cases


@pytest.mark.parametrize(("page", "heading", "matches"), _grammar_cases())
def test_the_output_grammar_is_the_walkers(page: str, heading: str, matches: bool, tmp_path: pathlib.Path) -> None:
    """The output grammar belongs to the manual's `.tooling/STYLE.md#what-an-output-matches`, which the walker and every
    guide harness follow, so this harness runs the walker's own cases: each section of the walker's fixture page and of
    the page with a carriage return inside a line, which this test writes as the walker's fixture test does, runs its
    bash block, and its output block matches what the block printed in the sections the grammar accepts alone."""
    if page == "carriage":
        path = tmp_path / "carriage-return.md"
        path.write_bytes(_CARRIAGE_PAGE.encode("utf-8"))
    else:
        path = MANUAL / _PLACEHOLDERS_PAGE
    assert path.is_file(), f"{path} is missing"
    program, shown = (block for block in _blocks(path.name, _section(_read(path), heading)) if block.code)
    script = tmp_path / "block.sh"
    script.write_bytes(program.code.encode("utf-8"))
    result = subprocess.run([_bash(), str(script)], capture_output=True, timeout=_TIMEOUT, check=True)
    assert _printed_as(shown.code, _text(result.stdout)) is matches, f"## {heading}: {result.stdout!r}"
