import unittest

from converter import celsius_to_fahrenheit


class ConverterTest(unittest.TestCase):
    def test_boiling(self):
        self.assertAlmostEqual(celsius_to_fahrenheit(100), 212.0)

    def test_freezing(self):
        self.assertAlmostEqual(celsius_to_fahrenheit(0), 32.0)


if __name__ == "__main__":
    unittest.main()
