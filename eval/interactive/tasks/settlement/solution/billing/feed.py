import re


def normalize(events):
    if not isinstance(events, list):
        raise ValueError("expected an event list")
    result = []
    for item in events:
        if not isinstance(item, dict) or item.get("kind") not in ("sale", "refund"):
            raise ValueError("invalid event")
        identifiers = {"id", "merchant"}
        if item["kind"] == "refund":
            identifiers.add("sale")
        price = "amount" if "amount" in item else "cents"
        if set(item) != identifiers | {"kind", price}:
            raise ValueError("invalid fields")
        for key in identifiers:
            if not isinstance(item[key], str) or not re.fullmatch(r"[A-Za-z0-9_-]+", item[key]):
                raise ValueError("invalid identifier")
        event = dict(item)
        if price == "amount":
            amount = event.pop("amount")
            if not isinstance(amount, str) or not re.fullmatch(r"(?:0|[1-9][0-9]{0,5})\.[0-9]{2}", amount):
                raise ValueError("invalid amount")
            event["cents"] = int(amount.replace(".", ""))
        if type(event["cents"]) is not int or not 1 <= event["cents"] <= 99_999_999:
            raise ValueError("invalid cents")
        result.append(event)
    return result
