import csv
from io import StringIO


def decode(text):
    return [row for row in csv.reader(StringIO(text, newline=""), delimiter=";") if row]
