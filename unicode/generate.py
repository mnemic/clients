# SPDX-License-Identifier: Apache-2.0
"""Writes the two case tables every client shares from Unicode 16.0.0's UnicodeData.txt (plain or gzip-compressed).

Usage: python -I unicode/generate.py <UnicodeData.txt> unicode/
It writes name-case-16.0.0.txt, the simple uppercase mappings names compare by, and value-fold-16.0.0.txt, the simple
lowercase mappings STRING values compare, hash, sort and key by. The source is
https://www.unicode.org/Public/16.0.0/ucd/UnicodeData.txt; the script refuses any other file.
"""

import gzip
import hashlib
import os
import sys

SOURCE_SHA256 = "ff58e5823bd095166564a006e47d111130813dcf8bf234ef79fa51a870edb48f"
SOURCE_URL = "https://www.unicode.org/Public/16.0.0/ucd/UnicodeData.txt"

# (file, UnicodeData field, code points kept as they are, the header's two description lines)
TABLES = (
    (
        "name-case-16.0.0.txt",
        12,
        (0x0131, 0x017F),
        (
            "The simple uppercase mappings of Unicode 16.0.0 (UnicodeData.txt field 12) that Mnemic compares names by,",
            "except U+0131 and U+017F, which names keep as they are. One mapping per line: code point;uppercase, in hex.",
        ),
    ),
    (
        "value-fold-16.0.0.txt",
        13,
        (0x0130,),
        (
            "The simple lowercase mappings of Unicode 16.0.0 (UnicodeData.txt field 13) that Mnemic folds STRING values by",
            "when it compares, hashes, sorts or keys them without regard to case, except U+0130, which the fold keeps as it is."
            " One mapping per line: code point;lowercase, in hex.",
        ),
    ),
)


def read_source(source: str) -> list[list[str]]:
    with open(source, "rb") as file:
        raw = file.read()
    if raw[:2] == b"\x1f\x8b":
        raw = gzip.decompress(raw)
    sha = hashlib.sha256(raw).hexdigest()
    if sha != SOURCE_SHA256:
        raise SystemExit(f"{source} is not Unicode 16.0.0's UnicodeData.txt (SHA-256 {sha}).")
    return [line.split(";") for line in raw.decode("utf-8").splitlines()]


def write_table(records: list[list[str]], target: str, field: int, kept: tuple[int, ...], header: tuple[str, str]) -> None:
    rows = []
    for fields in records:
        if len(fields) <= field or not fields[field]:
            continue
        code_point = int(fields[0], 16)
        if code_point in kept:
            continue
        rows.append((code_point, int(fields[field], 16)))
    rows.sort()
    with open(target, "w", encoding="utf-8", newline="\n") as out:
        out.write(f"# {header[0]}\n")
        out.write(f"# {header[1]}\n")
        out.write(f"# Source: {SOURCE_URL}, SHA-256 {SOURCE_SHA256}.\n")
        out.write(f"# {len(rows)} mappings.\n")
        for code_point, mapped in rows:
            out.write(f"{code_point:04X};{mapped:04X}\n")


def main(source: str, folder: str) -> None:
    records = read_source(source)
    for name, field, kept, header in TABLES:
        write_table(records, os.path.join(folder, name), field, kept, header)


if __name__ == "__main__":
    if len(sys.argv) != 3:
        raise SystemExit("Usage: python -I unicode/generate.py <UnicodeData.txt> <folder>")
    main(sys.argv[1], sys.argv[2])
