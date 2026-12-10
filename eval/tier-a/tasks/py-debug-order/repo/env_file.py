"""Write a config string to a text file."""

from serialize import build_config


def render_env(options: dict) -> str:
    return "export " + build_config(options)

