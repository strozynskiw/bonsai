from dataclasses import dataclass


@dataclass
class Order:
    id: int
    account_id: str
    total: int
