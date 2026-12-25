import dataclasses
import hashlib


def to_json(order):
    return dataclasses.asdict(order)


def from_json(store, data):
    return store.add(customer_ref=data["customer_ref"], total=data["total"])


def signature(order, secret):
    text = "&".join(f"{name}={getattr(order, name)}" for name in ("customer_ref", "total"))
    return hashlib.sha256(f"{secret}:{text}".encode()).hexdigest()
