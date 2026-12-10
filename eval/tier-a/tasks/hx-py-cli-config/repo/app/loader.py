"""Reading the JSON configuration file."""

from __future__ import annotations

import json
from pathlib import Path

from .errors import ConfigError

DEFAULT_CONFIG_PATH = "app.json"


def default_path() -> str:
    """The config file used when nothing overrides it."""
    return DEFAULT_CONFIG_PATH


def load_file(path: str = DEFAULT_CONFIG_PATH) -> dict:
    """Return the JSON object stored at ``path`` (empty when it is missing)."""
    location = Path(path)
    try:
        text = location.read_text(encoding="utf-8")
    except FileNotFoundError:
        return {}
    except OSError as exc:
        raise ConfigError(f"cannot read config file {path}: {exc}") from exc
    try:
        data = json.loads(text)
    except json.JSONDecodeError as exc:
        raise ConfigError(f"invalid JSON in {path}: {exc.msg}") from exc
    if not isinstance(data, dict):
        raise ConfigError(f"config file must contain an object: {path}")
    return data
