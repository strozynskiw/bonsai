"""Build the canonical report independently of the source format."""
import re

PRIORITIES = ("urgent", "high", "normal", "low")
STATES = ("open", "pending", "resolved")


def normalize(record):
    if not isinstance(record, dict):
        return "record"
    ticket = {}
    for key in ("id", "title", "priority", "status", "minutes"):
        value = record.get(key)
        if not isinstance(value, str):
            return key
        value = value.strip(" \t")
        if key == "id":
            if not re.fullmatch(r"[tT]-[1-9][0-9]{0,8}", value):
                return key
            value = value.upper()
        elif key == "title":
            value = value.strip(" \t\r\n").replace("\r\n", "\n")
            if not 1 <= len(value) <= 160:
                return key
        elif key in ("priority", "status"):
            value = value.lower()
            if value not in (PRIORITIES if key == "priority" else STATES):
                return key
        else:
            if not re.fullmatch(r"0|[1-9][0-9]{0,4}", value) or int(value) > 10080:
                return key
            value = int(value)
        ticket[key] = value
    return ticket


def build(records):
    accepted, errors, replayed = {}, [], 0
    for i, record in enumerate(records, 1):
        value = normalize(record)
        if isinstance(value, str):
            errors.append({"record": i, "reason": value})
        elif value["id"] not in accepted:
            accepted[value["id"]] = value
        elif value == accepted[value["id"]]:
            replayed += 1
        else:
            errors.append({"record": i, "reason": "duplicate"})
    tickets = sorted(accepted.values(), key=lambda row: (PRIORITIES.index(row["priority"]), int(row["id"][2:])))
    totals = {
        "received": len(records), "accepted": len(tickets), "rejected": len(errors),
        "replayed": replayed, "minutes": sum(row["minutes"] for row in tickets),
        "byStatus": {state: sum(row["status"] == state for row in tickets) for state in STATES},
    }
    return {"tickets": tickets, "errors": errors, "totals": totals}
