import unittest
from support.records import parse


# Original cases
class Reader(unittest.TestCase):
    def test_jsonl(self):
        self.assertEqual(parse('jsonl', '{"id":"T-9"}\n'), [{"id": "T-9"}])

    def test_csv_quotes(self):
        rows = parse("csv", 'id,title,priority,status,minutes\nT-2,"Slow, again",normal,open,3')
        self.assertEqual(rows[0]["title"], "Slow, again")
