import csv
from io import StringIO


def unresolved(report):
    result = StringIO()
    writer = csv.writer(result, lineterminator="\n")
    writer.writerow(["id", "priority", "title", "minutes"])
    for row in report["tickets"]:
        if row["status"] == "resolved":
            continue
        title = row["title"]
        if title.startswith(("=", "+", "-", "@")):
            title = "'" + title
        writer.writerow([row["id"], row["priority"], title, row["minutes"]])
    return result.getvalue()
