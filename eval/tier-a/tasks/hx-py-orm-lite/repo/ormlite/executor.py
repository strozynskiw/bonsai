"""sqlite3 backed execution of compiled queries."""

from __future__ import annotations

import sqlite3
from typing import Any, Iterable

from .builder import Query
from .compiler import compile_count, compile_select
from .fields import Field


def adapt(value: Any) -> Any:
    if isinstance(value, bool):
        return int(value)
    return value


class Database:
    """A tiny connection wrapper: DDL, inserts and compiled selects."""

    def __init__(self, path: str = ":memory:") -> None:
        self._connection = sqlite3.connect(path)
        self._connection.row_factory = sqlite3.Row

    def create_table(self, model: type) -> None:
        columns = []
        for field in model.fields().values():
            piece = f'"{field.name}" {field.sql_type()}'
            if field.primary_key:
                piece += " PRIMARY KEY"
            if not field.nullable:
                piece += " NOT NULL"
            columns.append(piece)
        self._connection.execute(
            f'CREATE TABLE IF NOT EXISTS "{model.table()}" ({", ".join(columns)})'
        )
        self._connection.commit()

    def drop_table(self, model: type) -> None:
        self._connection.execute(f'DROP TABLE IF EXISTS "{model.table()}"')
        self._connection.commit()

    def query(self, model: type) -> Query:
        return Query(self, model)

    def insert(self, instance) -> Any:
        model = type(instance)
        names: list[str] = []
        params: list[Any] = []
        for name, field in model.fields().items():
            value = getattr(instance, name)
            if field.primary_key and value is None:
                continue
            names.append(f'"{field.name}"')
            params.append(adapt(value))
        if names:
            placeholders = ", ".join("?" for _ in names)
            sql = f'INSERT INTO "{model.table()}" ({", ".join(names)}) VALUES ({placeholders})'
        else:  # pragma: no cover - models always have at least one column
            sql = f'INSERT INTO "{model.table()}" DEFAULT VALUES'
        cursor = self._connection.execute(sql, params)
        self._connection.commit()
        primary: Field | None = next(
            (field for field in model.fields().values() if field.primary_key), None
        )
        if primary is not None and getattr(instance, primary.name) is None:
            setattr(instance, primary.name, cursor.lastrowid)
        return instance

    def insert_many(self, instances: Iterable) -> list:
        return [self.insert(instance) for instance in instances]

    def select(self, query: Query) -> list:
        sql, params = compile_select(query)
        rows = self._connection.execute(sql, params).fetchall()
        return [query.model.from_row(row) for row in rows]

    def count(self, query: Query) -> int:
        sql, params = compile_count(query)
        return int(self._connection.execute(sql, params).fetchone()["total"])

    def close(self) -> None:
        self._connection.close()
