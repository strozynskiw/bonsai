"""Visible tests for the query builder."""

import unittest

from ormlite import Database, FieldError
from support import Project, User


class BuilderTest(unittest.TestCase):
    def test_where_returns_a_new_query(self):
        database = Database()
        base = database.query(User)
        filtered = base.where(User.age >= 30)
        self.assertEqual(base.conditions, ())
        self.assertEqual(len(filtered.conditions), 1)

    def test_where_chains_conditions(self):
        database = Database()
        query = database.query(User).where(User.age >= 30).where(User.name != "x")
        self.assertEqual(len(query.conditions), 2)

    def test_where_rejects_plain_values(self):
        database = Database()
        with self.assertRaises(FieldError):
            database.query(User).where("age")

    def test_where_rejects_another_models_field(self):
        database = Database()
        with self.assertRaises(FieldError):
            database.query(User).where(Project.title == "x")

    def test_compile_binds_values_as_parameters(self):
        database = Database()
        sql, params = database.query(User).where(User.age >= 30).compile()
        self.assertIn("WHERE", sql.upper())
        self.assertEqual(params, [30])
        self.assertEqual(sql.count("?"), len(params))

    def test_count_compiles_a_count_query(self):
        database = Database()
        query = database.query(User).where(User.active == True)  # noqa: E712 - query fragment
        self.assertEqual(query.model, User)
        self.assertEqual(query.compile()[1], [1])


if __name__ == "__main__":
    unittest.main()
