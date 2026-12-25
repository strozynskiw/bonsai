from dataclasses import dataclass


@dataclass
class Order:
    id: int
    customer_ref: str
    total: int
