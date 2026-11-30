# SPDX-License-Identifier: Apache-2.0
"""Collection rules: the t-string tests need Python 3.14's syntax, so older interpreters leave them out."""

from __future__ import annotations

import sys

collect_ignore_glob = [] if sys.version_info >= (3, 14) else ["py314/*"]
