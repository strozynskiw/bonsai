"""Built-in defaults and the resolved configuration type."""

from __future__ import annotations

from dataclasses import dataclass

DEFAULTS = {
    "host": "127.0.0.1",
    "port": 8080,
    "timeout": 30.0,
    "debug": False,
    "log_level": "info",
}

LOG_LEVELS = ("debug", "info", "warning", "error")


@dataclass(frozen=True)
class Config:
    """The fully resolved service configuration."""

    host: str = DEFAULTS["host"]
    port: int = DEFAULTS["port"]
    timeout: float = DEFAULTS["timeout"]
    debug: bool = DEFAULTS["debug"]
    log_level: str = DEFAULTS["log_level"]
