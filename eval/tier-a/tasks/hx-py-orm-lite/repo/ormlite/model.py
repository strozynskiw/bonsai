"""Model base class and the metaclass that binds its fields."""

from __future__ import annotations

import sqlite3
from typing import Any, ClassVar

from .errors import FieldError
from .fields import Field


class ModelMeta(type):
    """Collect ``Field`` attributes declared on the class body."""

    def __new__(mcls, name: str, bases: tuple, namespace: dict, **kwargs: Any):
        cls = super().__new__(mcls, name, bases, namespace, **kwargs)
        declared = {
            key: value for key, value in namespace.items() if isinstance(value, Field)
        }
        for key, field in declared.items():
            field.bind(cls, key)
        fields = dict(getattr(cls, "_fields", {}))
        fields.update(declared)
        cls._fields = fields
        cls._table = namespace.get("__tablename__") or f"{name.lower()}s"
        return cls


class Model(metaclass=ModelMeta):
    """A row type backed by one table."""

    __tablename__: ClassVar[Any] = None
    _fields: ClassVar[dict[str, Field]] = {}
    _table: ClassVar[str] = ""

    def __init__(self, **values: Any) -> None:
        unknown = sorted(set(values) - set(self._fields))
        if unknown:
            raise FieldError(f"unknown field(s) for {type(self).__name__}: {unknown}")
        for name, field in self._fields.items():
            setattr(self, name, values[name] if name in values else field.default)

    @classmethod
    def table(cls) -> str:
        return cls._table

    @classmethod
    def fields(cls) -> dict[str, Field]:
        return dict(cls._fields)

    @classmethod
    def field(cls, name: str) -> Field:
        try:
            return cls._fields[name]
        except KeyError:
            raise FieldError(f"{cls.__name__} has no field {name!r}") from None

    @classmethod
    def require_field(cls, candidate: Any) -> Field:
        """Return ``candidate`` if it is one of this model's own fields."""
        for field in cls._fields.values():
            if field is candidate:
                return field
        raise FieldError(f"{candidate!r} is not a field of {cls.__name__}")

    @classmethod
    def from_row(cls, row: sqlite3.Row) -> "Model":
        values: dict[str, Any] = {}
        for name, field in cls._fields.items():
            raw = row[field.name]
            values[name] = bool(raw) if field.kind == "boolean" and raw is not None else raw
        return cls(**values)

    def to_dict(self) -> dict[str, Any]:
        return {name: getattr(self, name) for name in self._fields}

    def __eq__(self, other: Any) -> bool:
        return isinstance(other, type(self)) and self.to_dict() == other.to_dict()

    def __repr__(self) -> str:
        values = ", ".join(f"{key}={value!r}" for key, value in self.to_dict().items())
        return f"{type(self).__name__}({values})"
