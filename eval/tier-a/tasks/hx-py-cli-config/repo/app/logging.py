"""Logging setup derived from the resolved configuration."""

from __future__ import annotations

import logging
from typing import Any

from .defaults import Config

LEVELS = {
    "debug": logging.DEBUG,
    "info": logging.INFO,
    "warning": logging.WARNING,
    "error": logging.ERROR,
}


def logging_config(config: Config) -> dict[str, Any]:
    """The ``logging.config.dictConfig`` payload matching ``config``."""
    level = LEVELS[config.log_level]
    return {
        "version": 1,
        "level": level,
        "debug": config.debug,
        "handlers": {"console": {"class": "logging.StreamHandler"}},
        "root": {"handlers": ["console"], "level": level},
    }
