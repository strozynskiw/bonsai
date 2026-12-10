"""Column descriptors and the comparisons they build."""

from __future__ import annotations

from typing import Any, Optional

from .errors import FieldError

KINDS = ("text", "integer", "boolean")


class Condition:
    """A comparison between one model column and a value."""

    def __init__(self, field: "Field", operator: str, value: Any) -> None:
        self.field = field
        self.operator = operator
        self.value = value

    def __repr__(self) -> str:
        return f"<Condition {self.field!r} {self.operator} {self.value!r}>"


class Field:
    """A model column.

    Comparing a field builds a :class:`Condition` instead of a boolean, which
    is what makes ``User.age >= 30`` usable in a query.
    """

    __hash__ = object.__hash__

    def __init__(
        self,
        kind: str = "text",
        primary_key: bool = False,
        nullable: bool = True,
        default: Any = None,
    ) -> None:
        if kind not in KINDS:
            raise FieldError(f"unknown field kind: {kind!r}")
        self.kind = kind
        self.primary_key = primary_key
        self.nullable = nullable
        self.default = default
        self.name: Optional[str] = None
        self.model: Optional[type] = None

    def bind(self, model: type, name: str) -> "Field":
        """Attach the field to the model class under its attribute name."""
        self.model = model
        self.name = name
        return self

    def sql_type(self) -> str:
        return {"text": "TEXT", "integer": "INTEGER", "boolean": "INTEGER"}[self.kind]

    def __repr__(self) -> str:
        owner = self.model.__name__ if self.model is not None else "unbound"
        return f"<Field {owner}.{self.name}>"

    # Comparisons are query fragments, not booleans.
    def __eq__(self, other: Any) -> Condition:  # type: ignore[override]
        return Condition(self, "=", other)

    def __ne__(self, other: Any) -> Condition:  # type: ignore[override]
        return Condition(self, "!=", other)

    def __lt__(self, other: Any) -> Condition:
        return Condition(self, "<", other)

    def __le__(self, other: Any) -> Condition:
        return Condition(self, "<=", other)

    def __gt__(self, other: Any) -> Condition:
        return Condition(self, ">", other)

    def __ge__(self, other: Any) -> Condition:
        return Condition(self, ">=", other)
