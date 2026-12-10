"""Command line entry point."""

from __future__ import annotations

import argparse
import os
from typing import Mapping, Optional, Sequence

from .defaults import DEFAULTS, Config, coerce_text, validate
from .env import CONFIG_PATH_ENV, read_env
from .loader import DEFAULT_CONFIG_PATH, file_values


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="app", description="Run the service.")
    parser.add_argument("--config", default=None, help="path to the JSON config file")
    parser.add_argument("--host", default=None)
    parser.add_argument("--port", default=None)
    parser.add_argument("--timeout", default=None)
    parser.add_argument("--debug", action=argparse.BooleanOptionalAction, default=None)
    parser.add_argument("--log-level", default=None)
    return parser


def flag_values(args: argparse.Namespace) -> dict:
    """Only the flags the caller actually passed."""
    provided = {}
    for key in DEFAULTS:
        value = getattr(args, key, None)
        if value is not None:
            provided[key] = value
    return provided


def main(
    argv: Optional[Sequence[str]] = None,
    env: Optional[Mapping[str, str]] = None,
) -> Config:
    """Resolve the configuration and return it."""
    environ = os.environ if env is None else env
    args = build_parser().parse_args(argv)

    explicit_path = args.config or environ.get(CONFIG_PATH_ENV)
    path = explicit_path or DEFAULT_CONFIG_PATH

    values = dict(DEFAULTS)
    values.update(file_values(path, required=explicit_path is not None))
    for key, raw in read_env(environ).items():
        values[key] = coerce_text(key, raw)
    for key, value in flag_values(args).items():
        values[key] = coerce_text(key, value) if isinstance(value, str) else value
    return validate(Config(**values))
