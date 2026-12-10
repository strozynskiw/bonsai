"""Human readable rendering of a resolved configuration."""

from __future__ import annotations

from .defaults import Config

FIELDS = ("host", "port", "timeout", "debug", "log_level")


def describe_config(config: Config) -> str:
    """One ``key=value`` line per setting."""
    return "\n".join(
        [
            f"host={config.host}",
            f"port={config.port}",
            f"timeout={config.timeout}s",
            f"debug={'on' if config.debug else 'off'}",
            f"log_level={config.log_level}",
        ]
    )


def as_dict(config: Config) -> dict:
    """The resolved settings as a plain mapping."""
    return {key: getattr(config, key) for key in FIELDS}
