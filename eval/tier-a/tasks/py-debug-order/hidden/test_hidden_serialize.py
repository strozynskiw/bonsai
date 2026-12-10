import unittest

from serialize import build_config


OPTIONS_A = {
    "zebra": 8,
    "apple": 1,
    "mango": 6,
    "banana": 2,
    "cherry": 3,
    "date": 4,
    "fig": 5,
    "grape": 7,
}
EXPECTED_A = "apple=1;banana=2;cherry=3;date=4;fig=5;grape=7;mango=6;zebra=8"

OPTIONS_B = {
    "wrench": 4,
    "hammer": 1,
    "nail": 2,
    "screw": 3,
    "drill": 5,
    "saw": 6,
    "tape": 7,
    "level": 8,
}
EXPECTED_B = "drill=5;hammer=1;level=8;nail=2;saw=6;screw=3;tape=7;wrench=4"


class Hidden(unittest.TestCase):
    def test_stable_sorted_order(self):
        self.assertEqual(build_config(OPTIONS_A), EXPECTED_A)

    def test_second_input_stable_sorted(self):
        self.assertEqual(build_config(OPTIONS_B), EXPECTED_B)

    def test_repeated_calls_identical(self):
        outputs = {build_config(OPTIONS_A) for _ in range(50)}
        self.assertEqual(outputs, {EXPECTED_A})

    def test_empty(self):
        self.assertEqual(build_config({}), "")

    def test_values_preserved(self):
        out = build_config({"k2": "v2", "k1": "v1"})
        self.assertEqual(out, "k1=v1;k2=v2")


if __name__ == "__main__":
    unittest.main()

