import unittest
from support.report import build


# Original cases
class Report(unittest.TestCase):
    def test_empty(self):
        self.assertEqual(build([])["totals"]["received"], 0)

    def test_retry(self):
        ticket = dict(id="T-1", title="Help", priority="low", status="open", minutes="10")
        self.assertEqual(build([ticket, ticket])["totals"]["minutes"], 10)
