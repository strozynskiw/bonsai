import unittest
from support.export import unresolved


# Original cases
class Export(unittest.TestCase):
    def test_empty(self):
        self.assertEqual(unresolved({"tickets": []}), "id,priority,title,minutes\n")

    def test_resolved(self):
        ticket = dict(id="T-1", title="Help", priority="low", status="resolved", minutes=10)
        self.assertEqual(unresolved({"tickets": [ticket]}), "id,priority,title,minutes\n")


class Formula(unittest.TestCase):
    def test_formula_is_text(self):
        row = dict(id="T-3", title="@sum", priority="high", status="open", minutes=5)
        self.assertTrue(unresolved({"tickets": [row]}).endswith("T-3,high,'@sum,5\n"))
