import pathlib
import sqlite3

from .models import Order

SCHEMA = pathlib.Path(__file__).parent.parent / "schema.sql"


class Store:
    def __init__(self):
        self.db = sqlite3.connect(":memory:")
        self.db.row_factory = sqlite3.Row
        self.db.executescript(SCHEMA.read_text())

    def add(self, customer_ref, total):
        cursor = self.db.execute(
            "INSERT INTO orders (customer_ref, total) VALUES (?, ?)", (customer_ref, total)
        )
        return self.get(cursor.lastrowid)

    def get(self, order_id):
        row = self.db.execute("SELECT * FROM orders WHERE id = ?", (order_id,)).fetchone()
        return Order(**dict(row)) if row else None

    def by_customer_ref(self, customer_ref):
        rows = self.db.execute(
            "SELECT * FROM orders WHERE customer_ref = :customer_ref ORDER BY id",
            {"customer_ref": customer_ref},
        )
        return [Order(**dict(row)) for row in rows]
