"""Visible tests for the sqlite3 executor."""

import unittest

from ormlite import Database
from support import User, seed


class ExecutorTest(unittest.TestCase):
    def setUp(self):
        self.database = Database()
        seed(self.database)

    def tearDown(self):
        self.database.close()

    def test_insert_assigns_primary_keys(self):
        rows = self.database.query(User).all()
        self.assertEqual([row.id for row in rows], [1, 2, 3, 4])

    def test_select_returns_model_instances(self):
        first = self.database.query(User).first()
        self.assertIsInstance(first, User)
        self.assertEqual(first.name, "delta")

    def test_where_filters_rows(self):
        names = [row.name for row in self.database.query(User).where(User.age >= 35).all()]
        self.assertEqual(names, ["delta", "charlie"])

    def test_boolean_round_trip(self):
        active = self.database.query(User).where(User.active == False).all()  # noqa: E712
        self.assertEqual([row.name for row in active], ["alpha"])
        self.assertIs(active[0].active, False)

    def test_count_ignores_selected_rows(self):
        query = self.database.query(User).where(User.age < 40)
        self.assertEqual(query.count(), 3)

    def test_null_comparison_uses_is_null(self):
        self.database.insert(User(name="echo", email="echo@example.com", age=None))
        self.assertEqual(self.database.query(User).where(User.age == None).count(), 1)  # noqa: E711

    def test_create_table_is_idempotent(self):
        self.database.create_table(User)
        self.assertEqual(self.database.query(User).count(), 4)


if __name__ == "__main__":
    unittest.main()
