"""Hidden checks for ordering and limiting in the query builder."""

import unittest

from ormlite import Database, Field, FieldError, Model


class Record(Model):
    __tablename__ = "hidden_records"

    id = Field("integer", primary_key=True)
    name = Field("text")
    score = Field("integer")
    team = Field("text")
    active = Field("boolean", default=True)


class Other(Model):
    __tablename__ = "hidden_other"

    id = Field("integer", primary_key=True)
    title = Field("text")


def build():
    database = Database()
    database.create_table(Record)
    database.insert_many(
        [
            Record(name="delta", score=30, team="blue", active=True),
            Record(name="alpha", score=30, team="red", active=False),
            Record(name="charlie", score=29, team="blue", active=True),
            Record(name="bravo", score=41, team="red", active=True),
        ]
    )
    return database


def names(rows):
    return [row.name for row in rows]


class HiddenOrdering(unittest.TestCase):
    def setUp(self):
        self.database = build()

    def tearDown(self):
        self.database.close()

    def test_order_by_ascending(self):
        rows = self.database.query(Record).order_by(Record.name).all()
        self.assertEqual(names(rows), ["alpha", "bravo", "charlie", "delta"])

    def test_order_by_descending(self):
        rows = self.database.query(Record).order_by(Record.name, desc=True).all()
        self.assertEqual(names(rows), ["delta", "charlie", "bravo", "alpha"])

    def test_second_call_appends_to_the_first(self):
        rows = self.database.query(Record).order_by(Record.score).order_by(Record.name).all()
        self.assertEqual(names(rows), ["charlie", "alpha", "delta", "bravo"])

    def test_desc_only_applies_to_its_own_fields(self):
        rows = (
            self.database.query(Record)
            .order_by(Record.team, desc=True)
            .order_by(Record.name)
            .all()
        )
        self.assertEqual(names(rows), ["alpha", "bravo", "charlie", "delta"])

    def test_limit_truncates_the_ordered_result(self):
        rows = self.database.query(Record).order_by(Record.name).limit(2).all()
        self.assertEqual(names(rows), ["alpha", "bravo"])

    def test_limit_zero_returns_nothing(self):
        self.assertEqual(self.database.query(Record).order_by(Record.name).limit(0).all(), [])

    def test_limit_none_lifts_a_previous_limit(self):
        rows = self.database.query(Record).limit(2).limit(None).all()
        self.assertEqual(len(rows), 4)

    def test_count_ignores_ordering_and_limit(self):
        query = (
            self.database.query(Record)
            .where(Record.score >= 30)
            .order_by(Record.name)
            .limit(1)
        )
        self.assertEqual(query.count(), 3)

    def test_first_honours_ordering(self):
        first = self.database.query(Record).order_by(Record.score, desc=True).first()
        self.assertEqual(first.name, "bravo")

    def test_first_honours_an_empty_limit(self):
        self.assertIsNone(self.database.query(Record).order_by(Record.name).limit(0).first())

    def test_chaining_does_not_mutate_the_earlier_query(self):
        base = self.database.query(Record)
        ordered = base.order_by(Record.name)
        limited = ordered.limit(2)
        self.assertEqual(names(base.all()), ["delta", "alpha", "charlie", "bravo"])
        self.assertEqual(len(ordered.all()), 4)
        self.assertEqual(len(limited.all()), 2)

    def test_order_by_rejects_plain_strings(self):
        with self.assertRaises(FieldError):
            self.database.query(Record).order_by("name")

    def test_order_by_rejects_a_mixed_call(self):
        with self.assertRaises(FieldError):
            self.database.query(Record).order_by(Record.name, "score")

    def test_order_by_rejects_another_models_field(self):
        with self.assertRaises(FieldError):
            self.database.query(Record).order_by(Other.title)

    def test_order_by_rejects_an_unbound_field(self):
        with self.assertRaises(FieldError):
            self.database.query(Record).order_by(Field("text"))

    def test_negative_limit_is_a_value_error(self):
        with self.assertRaises(ValueError):
            self.database.query(Record).limit(-1)

    def test_limit_is_bound_as_a_parameter(self):
        sql, params = (
            self.database.query(Record)
            .where(Record.score >= 30)
            .order_by(Record.name, desc=True)
            .limit(2)
            .compile()
        )
        self.assertEqual(params, [30, 2])
        self.assertEqual(sql.count("?"), len(params))
        self.assertIn("ORDER BY", sql.upper())
        self.assertTrue(sql.upper().rstrip().endswith("LIMIT ?"))

    def test_order_and_limit_without_where(self):
        sql, params = self.database.query(Record).order_by(Record.name).limit(3).compile()
        self.assertEqual(params, [3])
        self.assertNotIn("WHERE", sql.upper())

    def test_limit_zero_compiles_to_a_bound_zero(self):
        sql, params = self.database.query(Record).limit(0).compile()
        self.assertEqual(params, [0])
        self.assertTrue(sql.upper().rstrip().endswith("LIMIT ?"))


if __name__ == "__main__":
    unittest.main()
