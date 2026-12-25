import hashlib


def to_json(order):
    return {"id": order.id, "customer_ref": order.account_id, "total": order.total}


def from_json(store, data):
    return store.add(account_id=data["customer_ref"], total=data["total"])


def signature(order, secret):
    text = f"customer_ref={order.account_id}&total={order.total}"
    return hashlib.sha256(f"{secret}:{text}".encode()).hexdigest()
