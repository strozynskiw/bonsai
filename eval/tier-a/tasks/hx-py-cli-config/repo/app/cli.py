"""Command line entry point."""

from __future__ import annotations

import argparse
import os
from typing import Mapping, Optional, Sequence

from .defaults import DEFAULTS, Config
from .env import config_path, read_env
from .loader import load_file


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="app", description="Run the service.")
    parser.add_argument("--config", default=None, help="path to the JSON config file")
    parser.add_argument("--host", default=DEFAULTS["host"])
    parser.add_argument("--port", type=int, default=DEFAULTS["port"])
    parser.add_argument("--timeout", type=float, default=DEFAULTS["timeout"])
    parser.add_argument("--debug", action="store_true", default=DEFAULTS["debug"])
    parser.add_argument("--log-level", default=DEFAULTS["log_level"])
    return parser


def main(
    argv: Optional[Sequence[str]] = None,
    env: Optional[Mapping[str, str]] = None,
) -> Config:
    """Resolve the configuration and return it."""
    environ = os.environ if env is None else env
    args = build_parser().parse_args(argv)

    values = dict(DEFAULTS)
    values.update(load_file(args.config or config_path(environ)))
    values.update(read_env(environ))
    values.update(
        {key: value for key, value in vars(args).items() if key != "config"}
    )
    return Config(**values)
