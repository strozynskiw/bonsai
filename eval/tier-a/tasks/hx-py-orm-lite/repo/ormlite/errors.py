"""Errors raised by the tiny ORM."""

from __future__ import annotations


class OrmError(Exception):
    """Base class for every error raised by ``ormlite``."""


class FieldError(OrmError):
    """A field is unknown, unbound or does not belong to the model."""


class QueryError(OrmError):
    """A query cannot be compiled into supported SQL."""
