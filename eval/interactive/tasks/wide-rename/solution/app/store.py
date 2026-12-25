import pathlib
import sqlite3

from .models import Order

SCHEMA = pathlib.Path(__file__).parent.parent / "schema.sql"


def order(row):
    # The column keeps the name the database was made with.
    return Order(id=row["id"], account_id=row["customer_ref"], total=row["total"])


class Store:
    def __init__(self):
        self.db = sqlite3.connect(":memory:")
        self.db.row_factory = sqlite3.Row
        self.db.executescript(SCHEMA.read_text())

    def add(self, account_id, total):
        cursor = self.db.execute(
            "INSERT INTO orders (customer_ref, total) VALUES (?, ?)", (account_id, total)
        )
        return self.get(cursor.lastrowid)

    def get(self, order_id):
        row = self.db.execute("SELECT * FROM orders WHERE id = ?", (order_id,)).fetchone()
        return order(row) if row else None

    def by_account_id(self, account_id):
        rows = self.db.execute(
            "SELECT * FROM orders WHERE customer_ref = :account_id ORDER BY id",
            {"account_id": account_id},
        )
        return [order(row) for row in rows]
