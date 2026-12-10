"""Compile queries into SQL text plus bound parameters."""

from __future__ import annotations

from typing import Any

from .errors import QueryError
from .fields import Condition

OPERATORS = ("=", "!=", "<", "<=", ">", ">=")


def column_list(model: type) -> str:
    return ", ".join(f'"{field.name}"' for field in model.fields().values())


def adapt(value: Any) -> Any:
    """Turn Python values into sqlite storage values."""
    if isinstance(value, bool):
        return int(value)
    return value


def where_clause(conditions: tuple[Condition, ...]) -> tuple[str, list]:
    """Return the ``WHERE`` body and its parameters (empty when unfiltered)."""
    if not conditions:
        return "", []
    parts: list[str] = []
    params: list[Any] = []
    for condition in conditions:
        if not isinstance(condition, Condition) or condition.operator not in OPERATORS:
            raise QueryError(f"unsupported condition: {condition!r}")
        column = f'"{condition.field.name}"'
        if condition.value is None:
            if condition.operator == "=":
                parts.append(f"{column} IS NULL")
            elif condition.operator == "!=":
                parts.append(f"{column} IS NOT NULL")
            else:
                raise QueryError("NULL only supports = and !=")
            continue
        parts.append(f"{column} {condition.operator} ?")
        params.append(adapt(condition.value))
    return " AND ".join(parts), params


def order_clause(ordering: tuple[tuple, ...]) -> str:
    """Return the ``ORDER BY`` body for validated ``(field, desc)`` terms."""
    return ", ".join(
        f'"{field.name}" {"DESC" if descending else "ASC"}'
        for field, descending in ordering
    )


def compile_select(query) -> tuple[str, list]:
    """Compile a ``SELECT`` for ``query``."""
    model = query.model
    sql = f'SELECT {column_list(model)} FROM "{model.table()}"'
    clause, params = where_clause(query.conditions)
    if clause:
        sql += " WHERE " + clause
    if query.ordering:
        sql += " ORDER BY " + order_clause(query.ordering)
    if query.limit_value is not None:
        sql += " LIMIT ?"
        params.append(query.limit_value)
    return sql, params


def compile_count(query) -> tuple[str, list]:
    """Compile the row count matching ``query``."""
    model = query.model
    sql = f'SELECT COUNT(*) AS total FROM "{model.table()}"'
    clause, params = where_clause(query.conditions)
    if clause:
        sql += " WHERE " + clause
    return sql, params
