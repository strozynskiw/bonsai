"""Serialize configuration options into a compact string."""


def build_config(options: dict) -> str:
    """Render ``key=value`` pairs joined by semicolons.

    The output must be stable: the same ``options`` dict always produces
    the same string, with keys in sorted order.
    """
    return ";".join(f"{key}={options[key]}" for key in sorted(options))
