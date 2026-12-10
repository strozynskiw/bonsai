import unittest

from converter import celsius_to_fahrenheit, fahrenheit_to_celsius


class HiddenConverter(unittest.TestCase):
    def test_freezing(self):
        self.assertAlmostEqual(fahrenheit_to_celsius(32), 0.0)

    def test_boiling(self):
        self.assertAlmostEqual(fahrenheit_to_celsius(212), 100.0)

    def test_body_temp(self):
        self.assertAlmostEqual(fahrenheit_to_celsius(98.6), 37.0)

    def test_round_trip(self):
        self.assertAlmostEqual(fahrenheit_to_celsius(celsius_to_fahrenheit(37)), 37.0)


if __name__ == "__main__":
    unittest.main()
