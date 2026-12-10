import unittest

from serialize import build_config


class SerializeTests(unittest.TestCase):
    def test_keys_sorted(self):
        self.assertEqual(
            build_config({"b": 2, "a": 1, "c": 3}),
            "a=1;b=2;c=3",
        )

    def test_empty(self):
        self.assertEqual(build_config({}), "")


if __name__ == "__main__":
    unittest.main()

