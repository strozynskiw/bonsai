def unresolved(report):
    result = "id,priority,title,minutes\n"
    for row in report["tickets"]:
        result += "{id},{priority},{title},{minutes}\n".format(**row)
    return result
