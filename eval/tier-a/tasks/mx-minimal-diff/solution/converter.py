"""Temperature conversion helpers."""


def celsius_to_fahrenheit(celsius):
    """Celsius -> Fahrenheit."""
    return celsius * 9.0 / 5.0 + 32.0


def fahrenheit_to_celsius(fahrenheit):
    """Fahrenheit -> Celsius."""
    return (fahrenheit - 32.0) * 5.0 / 9.0
