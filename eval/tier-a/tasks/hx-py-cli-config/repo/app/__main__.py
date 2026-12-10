"""``python -m app`` entry point."""

from __future__ import annotations

import sys
from typing import Optional, Sequence

from .cli import main
from .report import describe_config


def run(argv: Optional[Sequence[str]] = None) -> int:
    """Resolve the configuration, print it and return an exit code."""
    print(describe_config(main(argv)))
    return 0


if __name__ == "__main__":
    raise SystemExit(run(sys.argv[1:]))
