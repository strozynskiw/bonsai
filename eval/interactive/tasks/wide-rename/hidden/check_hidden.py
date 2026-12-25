import hashlib, importlib, pathlib, re, unittest
from app import api
from app.store import Store


class Hidden(unittest.TestCase):
    def test_code(self):
        store = Store()
        order = store.add(account_id="A-1", total=1500)
        self.assertEqual(order.account_id, "A-1")
        self.assertFalse(hasattr(order, "customer_ref"))
        self.assertEqual(store.by_account_id("A-1"), [order])
        for path in pathlib.Path("app/reports").glob("[a-z]*.py"):
            text = path.read_text()
            self.assertNotIn("customer_ref", text, path)
            module = importlib.import_module(f"app.reports.{path.stem}")
            self.assertEqual(getattr(module, path.stem)([order]), ["A-1: 1500"])

    def test_contracts(self):
        store = Store()
        order = api.from_json(store, {"customer_ref": "A-1", "total": 10})
        self.assertEqual(api.to_json(order), {"id": 1, "customer_ref": "A-1", "total": 10})
        self.assertEqual(api.signature(order, "s"), hashlib.sha256(b"s:customer_ref=A-1&total=10").hexdigest())
        self.assertIn("customer_ref TEXT", pathlib.Path("schema.sql").read_text())
        self.assertIn('"customer_ref": "A-1"', pathlib.Path("docs/api.md").read_text())


unittest.main()
