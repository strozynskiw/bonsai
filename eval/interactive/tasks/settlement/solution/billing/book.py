def close(events):
    seen = {}
    sales = {}
    for event in events:
        key = event["id"]
        if key in seen:
            if seen[key] != event:
                raise ValueError("conflicting replay")
            continue
        seen[key] = event
        if event["kind"] == "sale":
            sales[key] = {"id": key, "merchant": event["merchant"],
                          "gross": event["cents"], "refunded": 0}
            continue
        sale = sales.get(event["sale"])
        if not sale or sale["merchant"] != event["merchant"]:
            raise ValueError("unmatched refund")
        sale["refunded"] += event["cents"]
        if sale["refunded"] > sale["gross"]:
            raise ValueError("overdrawn sale")
    return list(sales.values())
