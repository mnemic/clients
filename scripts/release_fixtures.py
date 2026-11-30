# SPDX-License-Identifier: Apache-2.0
"""A repository's version files in miniature, laid out and formatted as this repository's are, for the tests."""

from __future__ import annotations

import json
import subprocess
from pathlib import Path

KEYS = ("typescript-client", "typescript-codegen", "python", "go", "go/otel", "java", "rust", "php")


def _json(data: object) -> str:
    return json.dumps(data, indent=2, ensure_ascii=False) + "\n"


def write_tree(root: Path, versions: dict[str, str] | None = None, mnemic_major: int = 1) -> dict[str, str]:
    """Writes every file the release script reads, each package at its version (1.2.0, go and otel 1.1.0, unless
    given), consistent with versions.json; returns the versions."""
    v = {
        "typescript-client": "1.2.0",
        "typescript-codegen": "1.2.0",
        "python": "1.2.0",
        "go": "1.1.0",
        "go/otel": "1.1.0",
        "java": "1.2.0",
        "rust": "1.2.0",
        "php": "1.2.0",
    }
    v.update(versions or {})
    files: dict[str, str] = {
        "versions.json": _json({"mnemicMajor": mnemic_major, "packages": {key: v[key] for key in KEYS}}),
        "typescript/package.json": _json({"name": "@mnemic/clients-typescript", "private": True}),
        "typescript/package-lock.json": _json(
            {
                "name": "@mnemic/clients-typescript",
                "lockfileVersion": 3,
                "requires": True,
                "packages": {
                    "": {"name": "@mnemic/clients-typescript", "workspaces": ["packages/*"]},
                    "node_modules/@mnemic/client": {"resolved": "packages/client", "link": True},
                    "node_modules/fast-check": {"version": "1.2.0", "dev": True, "license": "MIT"},
                    "packages/client": {"name": "@mnemic/client", "version": v["typescript-client"]},
                    "packages/codegen": {
                        "name": "@mnemic/codegen",
                        "version": v["typescript-codegen"],
                        "dependencies": {"@mnemic/client": v["typescript-client"]},
                    },
                },
            }
        ),
        "typescript/packages/client/package.json": _json(
            {"name": "@mnemic/client", "version": v["typescript-client"], "exports": {".": "./dist/index.js"}}
        ),
        "typescript/packages/client/jsr.json": _json(
            {"name": "@mnemic/client", "version": v["typescript-client"], "publish": {"include": ["src/**/*.ts"]}}
        ),
        "typescript/packages/codegen/package.json": _json(
            {
                "name": "@mnemic/codegen",
                "version": v["typescript-codegen"],
                "dependencies": {"@mnemic/client": v["typescript-client"]},
            }
        ),
        "typescript/packages/codegen/jsr.json": _json(
            {
                "name": "@mnemic/codegen",
                "version": v["typescript-codegen"],
                "imports": {"@mnemic/client": f"jsr:@mnemic/client@^{v['typescript-client']}"},
            }
        ),
        "python/pyproject.toml": (
            '# SPDX-License-Identifier: Apache-2.0\n\n[build-system]\nrequires = ["uv_build>=0.11.1,<0.12"]\n\n'
            f'[project]\nname = "mnemic"\nversion = "{v["python"]}"\nrequires-python = ">=3.11"\n\n'
            '[tool.example]\nversion = "9.9.9"\n'
        ),
        "python/uv.lock": (
            'version = 1\nrevision = 3\nrequires-python = ">=3.11"\n\n'
            '[[package]]\nname = "hypothesis"\nversion = "6.170.0"\n'
            'source = { registry = "https://pypi.org/simple" }\n\n'
            f'[[package]]\nname = "mnemic"\nversion = "{v["python"]}"\nsource = {{ editable = "." }}\n\n'
            '[package.optional-dependencies]\notel = [\n    { name = "opentelemetry-api" },\n]\n\n'
            '[package.metadata]\nrequires-dist = [{ name = "opentelemetry-api", specifier = ">=1.30" }]\n\n'
            '[[package]]\nname = "opentelemetry-api"\nversion = "1.45.2"\n'
            'source = { registry = "https://pypi.org/simple" }\n'
        ),
        "python/src/mnemic/_version.py": (
            f'# SPDX-License-Identifier: Apache-2.0\n"""The client\'s version."""\n\n__version__ = "{v["python"]}"\n'
        ),
        "go/go.mod": "module mnemic.io/go\n\ngo 1.26\n",
        "go/otel/go.mod": (
            "module mnemic.io/go/otel\n\ngo 1.26.0\n\nrequire (\n\tgo.opentelemetry.io/otel v1.47.0\n"
            f"\tmnemic.io/go v{v['go']}\n)\n\nrequire golang.org/x/sys v0.48.0 // indirect\n\n"
            "replace mnemic.io/go => ../\n"
        ),
        "java/settings.gradle.kts": 'rootProject.name = "mnemic-java"\n',
        "rust/Cargo.toml": (
            '[workspace]\nresolver = "3"\nmembers = ["protocol", "mnemic", "kit"]\n\n'
            f'[workspace.package]\nversion = "{v["rust"]}"\nedition = "2024"\n\n'
            f'[workspace.dependencies]\nmnemic-protocol = {{ path = "protocol", version = "={v["rust"]}" }}\n'
            'mnemic-kit = { path = "kit" }\nbytes = "1.10"\ntokio = { version = "1.47", default-features = false }\n'
        ),
        "rust/protocol/Cargo.toml": '[package]\nname = "mnemic-protocol"\nversion.workspace = true\n',
        "rust/mnemic/Cargo.toml": (
            f'[package]\nname = "mnemic"\nversion = "{v["rust"]}"\n\n[dependencies]\n'
            f'mnemic-protocol = {{ path = "../protocol", version = "{v["rust"]}" }}\nbytes.workspace = true\n'
        ),
        "rust/kit/Cargo.toml": '[package]\nname = "mnemic-kit"\nversion.workspace = true\npublish = false\n',
        "rust/Cargo.lock": (
            "# This file is automatically @generated by Cargo.\nversion = 4\n\n"
            '[[package]]\nname = "bytes"\nversion = "1.10.1"\n'
            'source = "registry+https://github.com/rust-lang/crates.io-index"\n\n'
            f'[[package]]\nname = "mnemic"\nversion = "{v["rust"]}"\n'
            'dependencies = [\n "bytes",\n "mnemic-protocol",\n]\n\n'
            f'[[package]]\nname = "mnemic-kit"\nversion = "{v["rust"]}"\n\n'
            f'[[package]]\nname = "mnemic-protocol"\nversion = "{v["rust"]}"\n'
        ),
        "php/src/Version.php": (
            "<?php\n\n// SPDX-License-Identifier: Apache-2.0\n\ndeclare(strict_types=1);\n\nnamespace Mnemic;\n\n"
            f"final class Version\n{{\n    public const string VERSION = '{v['php']}';\n\n"
            "    private function __construct() {}\n}\n"
        ),
        "python/CHANGELOG.md": f"# Changelog\n\n## {v['python']}\n\n- Read rows faster.\n",
    }
    files.update(java_guide(v["java"]))
    for path, text in files.items():
        file = root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text, encoding="utf-8", newline="\n")
    return v


def java_guide(version: str) -> dict[str, str]:
    """The pinned manual's Java guide in miniature, stating the version as a reader installs it: Gradle and Maven
    coordinates, the code generator's standalone jar and its Maven Central path; the generated file's first line names
    the server's release, which is no version of the client."""
    return {
        "spec/Clients/Java/README.md": (
            "# Java client\n\n```kotlin\ndependencies {\n"
            f'    implementation("io.mnemic:mnemic-client:{version}")\n}}\n```\n\n'
            "```xml\n<dependency>\n  <groupId>io.mnemic</groupId>\n  <artifactId>mnemic-client</artifactId>\n"
            f"  <version>{version}</version>\n</dependency>\n```\n"
        ),
        "spec/Clients/Java/codegen.md": (
            "# Code generation\n\n```shell\n"
            f"curl -fLO https://repo1.maven.org/maven2/io/mnemic/mnemic-codegen/{version}/"
            f"mnemic-codegen-{version}-standalone.jar\n"
            f"java -jar mnemic-codegen-{version}-standalone.jar --url tcps://db.example.com:5150/shop --out Shop.java\n"
            "```\n\n```java\n// Generated by mnemic-codegen from Mnemic 1.0.0: database 'shop', schema level 1.\n```\n"
        ),
    }


def write_java_guide(root: Path, version: str) -> None:
    """Moves the miniature guide to another version, as moving the spec pin to a newer manual does."""
    for path, text in java_guide(version).items():
        (root / path).write_text(text, encoding="utf-8", newline="\n")


def git(root: Path, *args: str) -> str:
    result = subprocess.run(
        ["git", "-c", "core.autocrlf=false", "-c", "user.name=Test", "-c", "user.email=test@example.invalid", *args],
        cwd=root,
        capture_output=True,
        text=True,
        check=True,
    )
    return result.stdout


def commit(root: Path, message: str) -> str:
    git(root, "add", "-A")
    git(root, "commit", "-q", "--allow-empty", "-m", message)
    return git(root, "rev-parse", "HEAD").strip()


def init_repository(root: Path) -> None:
    git(root, "init", "-q", "-b", "main")
