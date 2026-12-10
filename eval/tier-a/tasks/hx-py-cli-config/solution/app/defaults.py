"""Built-in defaults, the resolved configuration type and value coercion."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any

from .errors import ConfigError

DEFAULTS = {
    "host": "127.0.0.1",
    "port": 8080,
    "timeout": 30.0,
    "debug": False,
    "log_level": "info",
}

LOG_LEVELS = ("debug", "info", "warning", "error")

_TRUE_WORDS = ("1", "true", "yes", "on")
_FALSE_WORDS = ("0", "false", "no", "off")


@dataclass(frozen=True)
class Config:
    """The fully resolved service configuration."""

    host: str = DEFAULTS["host"]
    port: int = DEFAULTS["port"]
    timeout: float = DEFAULTS["timeout"]
    debug: bool = DEFAULTS["debug"]
    log_level: str = DEFAULTS["log_level"]


def coerce_text(key: str, value: Any) -> Any:
    """Coerce a string coming from the environment or the command line."""
    if not isinstance(value, str):
        raise ConfigError(f"invalid value for {key}: {value!r}")
    spec = DEFAULTS[key]
    if isinstance(spec, bool):
        folded = value.strip().lower()
        if folded in _TRUE_WORDS:
            return True
        if folded in _FALSE_WORDS:
            return False
        raise ConfigError(f"invalid boolean for {key}: {value!r}")
    if isinstance(spec, int):
        try:
            return int(value.strip())
        except ValueError:
            raise ConfigError(f"invalid integer for {key}: {value!r}") from None
    if isinstance(spec, float):
        try:
            return float(value.strip())
        except ValueError:
            raise ConfigError(f"invalid number for {key}: {value!r}") from None
    return value


def coerce_file(key: str, value: Any) -> Any:
    """Check that a JSON value already has the field's type."""
    spec = DEFAULTS[key]
    if isinstance(spec, bool):
        if not isinstance(value, bool):
            raise ConfigError(f"{key} must be a boolean in the config file")
        return value
    if isinstance(spec, int):
        if isinstance(value, bool) or not isinstance(value, int):
            raise ConfigError(f"{key} must be an integer in the config file")
        return value
    if isinstance(spec, float):
        if isinstance(value, bool) or not isinstance(value, (int, float)):
            raise ConfigError(f"{key} must be a number in the config file")
        return float(value)
    if not isinstance(value, str):
        raise ConfigError(f"{key} must be a string in the config file")
    return value


def validate(config: Config) -> Config:
    """Check the ranges that are shared by every source."""
    if not 1 <= config.port <= 65535:
        raise ConfigError(f"port out of range: {config.port}")
    if config.timeout <= 0:
        raise ConfigError(f"timeout must be positive: {config.timeout}")
    if config.log_level not in LOG_LEVELS:
        raise ConfigError(f"invalid log_level: {config.log_level!r}")
    return config
