# SPDX-License-Identifier: Apache-2.0
"""Code generation: typed models of a database's collections, from its catalog.

`read_catalog` reads the catalog of the database a connection is bound to through MQL, from `[Mnemic].[Collections]`,
`[Mnemic].[Enums]` and `[Mnemic].[Types]`, into plain JSON; `generate` writes the module of frozen dataclasses,
enums and collection descriptors that `mnemic.models` decodes rows into; `main` is the `mnemic-codegen` command,
also run as `python -m mnemic.codegen`. Generating needs nothing beyond the client itself.
"""

from __future__ import annotations

from mnemic.codegen._catalog import CodegenError, read_catalog, read_catalog_async
from mnemic.codegen._cli import is_current, main
from mnemic.codegen._render import generate

__all__ = ["CodegenError", "generate", "is_current", "main", "read_catalog", "read_catalog_async"]
