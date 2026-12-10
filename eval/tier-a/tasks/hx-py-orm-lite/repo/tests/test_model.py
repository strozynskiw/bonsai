"""Visible tests for model metadata."""

import unittest

from ormlite import FieldError
from support import Project, User


class ModelTest(unittest.TestCase):
    def test_fields_are_bound_to_the_class(self):
        self.assertIs(User.name.model, User)
        self.assertEqual(User.name.name, "name")
        self.assertIn("age", User.fields())

    def test_table_name_comes_from_the_class_body(self):
        self.assertEqual(User.table(), "users")
        self.assertEqual(Project.table(), "projects")

    def test_unknown_keyword_argument_is_rejected(self):
        with self.assertRaises(FieldError):
            User(nmae="typo")

    def test_unknown_field_lookup_is_rejected(self):
        with self.assertRaises(FieldError):
            User.field("nickname")

    def test_declared_defaults_are_applied(self):
        user = User(name="x", email="x@example.com")
        self.assertTrue(user.active)
        self.assertIsNone(user.id)

    def test_require_field_rejects_another_models_field(self):
        with self.assertRaises(FieldError):
            User.require_field(Project.title)

    def test_to_dict_lists_declared_fields(self):
        user = User(name="x", email="x@example.com", age=20)
        self.assertEqual(
            user.to_dict(),
            {"id": None, "name": "x", "email": "x@example.com", "age": 20, "active": True},
        )


if __name__ == "__main__":
    unittest.main()
