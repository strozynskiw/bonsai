import unittest
from support.export import unresolved


# Original cases
class Export(unittest.TestCase):
    def test_empty(self):
        self.assertEqual(unresolved({"tickets": []}), "id,priority,title,minutes\n")

    def test_resolved(self):
        ticket = dict(id="T-1", title="Help", priority="low", status="resolved", minutes=10)
        self.assertEqual(unresolved({"tickets": [ticket]}), "id,priority,title,minutes\n")
