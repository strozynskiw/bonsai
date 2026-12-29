import unittest
from support.report import build


# Original cases
class Report(unittest.TestCase):
    def test_empty(self):
        self.assertEqual(build([])["totals"]["received"], 0)

    def test_retry(self):
        ticket = dict(id="T-1", title="Help", priority="low", status="open", minutes="10")
        self.assertEqual(build([ticket, ticket])["totals"]["minutes"], 10)


class Priority(unittest.TestCase):
    def test_strips_metadata_and_normalizes(self):
        row = dict(id="t-3", title=" Help ", priority="High", status="OPEN", minutes="5", src="us")
        expected = dict(id="T-3", title="Help", priority="high", status="open", minutes=5)
        self.assertEqual(build([row])["tickets"], [expected])
