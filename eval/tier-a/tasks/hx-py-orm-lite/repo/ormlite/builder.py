"""Fluent query builder."""

from __future__ import annotations

from typing import TYPE_CHECKING, Optional

from .errors import FieldError
from .fields import Condition

if TYPE_CHECKING:  # pragma: no cover - typing only
    from .executor import Database
    from .model import Model


class Query:
    """An immutable description of one ``SELECT``."""

    def __init__(
        self,
        database: "Database",
        model: type,
        conditions: tuple[Condition, ...] = (),
    ) -> None:
        self._database = database
        self._model = model
        self._conditions = tuple(conditions)

    @property
    def model(self) -> type:
        return self._model

    @property
    def conditions(self) -> tuple[Condition, ...]:
        return self._conditions

    def _replace(self, **changes) -> "Query":
        values = {"conditions": self._conditions}
        values.update(changes)
        return Query(self._database, self._model, **values)

    def where(self, *conditions: Condition) -> "Query":
        """Return a new query narrowed by ``conditions`` (ANDed together)."""
        normalized = []
        for condition in conditions:
            if not isinstance(condition, Condition):
                raise FieldError("where() expects a field comparison")
            self._model.require_field(condition.field)
            normalized.append(condition)
        return self._replace(conditions=self._conditions + tuple(normalized))

    def all(self) -> list["Model"]:
        return self._database.select(self)

    def first(self) -> Optional["Model"]:
        rows = self.all()
        return rows[0] if rows else None

    def count(self) -> int:
        return self._database.count(self)

    def compile(self) -> tuple[str, list]:
        """Return ``(sql, params)`` for this query."""
        from .compiler import compile_select

        return compile_select(self)
