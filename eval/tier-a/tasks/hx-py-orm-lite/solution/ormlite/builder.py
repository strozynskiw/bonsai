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
        ordering: tuple[tuple, ...] = (),
        limit: Optional[int] = None,
    ) -> None:
        self._database = database
        self._model = model
        self._conditions = tuple(conditions)
        self._ordering = tuple(ordering)
        self._limit = limit

    @property
    def model(self) -> type:
        return self._model

    @property
    def conditions(self) -> tuple[Condition, ...]:
        return self._conditions

    @property
    def ordering(self) -> tuple[tuple, ...]:
        return self._ordering

    @property
    def limit_value(self) -> Optional[int]:
        return self._limit

    def _replace(self, **changes) -> "Query":
        values = {
            "conditions": self._conditions,
            "ordering": self._ordering,
            "limit": self._limit,
        }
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

    def order_by(self, *fields, desc: bool = False) -> "Query":
        """Append ordering terms; ``desc`` applies to this call's fields."""
        terms = []
        for field in fields:
            validated = self._model.require_field(field)
            terms.append((validated, bool(desc)))
        return self._replace(ordering=self._ordering + tuple(terms))

    def limit(self, count: Optional[int]) -> "Query":
        """Cap the number of returned rows; ``None`` removes the cap."""
        if count is not None:
            if isinstance(count, bool) or not isinstance(count, int):
                raise ValueError("limit() expects a non-negative int or None")
            if count < 0:
                raise ValueError("limit() expects a non-negative int or None")
        return self._replace(limit=count)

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
