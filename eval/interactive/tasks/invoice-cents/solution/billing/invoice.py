from dataclasses import dataclass

from .money import cents, exact


@dataclass
class Line:
    sku: str
    quantity: int
    unit_price: float
    discount: float = 0

    @property
    def total(self):
        return cents(self.quantity * exact(self.unit_price) * (100 - exact(self.discount)) / 100)


class Invoice:
    def __init__(self, number, lines=(), vat=23):
        self.number = number
        self.lines = list(lines)
        self.vat = vat

    def add(self, line):
        self.lines.append(line)

    @property
    def net(self):
        return sum((line.total for line in self.lines), exact(0))

    @property
    def tax(self):
        return cents(self.net * self.vat / 100)

    @property
    def total(self):
        return self.net + self.tax
