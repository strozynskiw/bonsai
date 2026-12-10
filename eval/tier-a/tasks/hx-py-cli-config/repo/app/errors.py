"""Configuration errors."""

from __future__ import annotations


class ConfigError(Exception):
    """A configuration value is missing, unparsable or out of range."""
