"""Environment variable handling."""

from __future__ import annotations

from typing import Mapping

from .loader import DEFAULT_CONFIG_PATH

ENV_KEYS = {
    "APP_HOST": "host",
    "APP_PORT": "port",
    "APP_TIMEOUT": "timeout",
    "APP_DEBUG": "debug",
    "APP_LOG_LEVEL": "log_level",
}

CONFIG_PATH_ENV = "APP_CONFIG"


def config_path(environ: Mapping[str, str]) -> str:
    """The config file named by the environment, or the default path."""
    return environ.get(CONFIG_PATH_ENV) or DEFAULT_CONFIG_PATH


def read_env(environ: Mapping[str, str]) -> dict[str, str]:
    """Return the raw environment values for the known settings."""
    return {key: environ[name] for name, key in ENV_KEYS.items() if name in environ}
