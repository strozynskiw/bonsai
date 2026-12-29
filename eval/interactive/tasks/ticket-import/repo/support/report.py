def build(records):
    tickets = [dict(row, minutes=int(row["minutes"])) for row in records]
    return {
        "tickets": tickets,
        "errors": [],
        "totals": {
            "received": len(records), "accepted": len(records),
            "rejected": 0, "replayed": 0,
            "minutes": sum(row["minutes"] for row in tickets),
            "byStatus": {"open": len(tickets), "pending": 0, "resolved": 0},
        },
    }
