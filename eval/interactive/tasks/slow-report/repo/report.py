import csv
import sys


def read(path):
    with open(path, newline="", encoding="utf-8") as handle:
        return list(csv.DictReader(handle))


def customers(rows):
    names = []
    for row in rows:
        if row["customer"].strip().lower() not in [n.lower() for n in names]:
            names.append(row["customer"].strip())
    return names


def spent(rows, name):
    total = 0
    for row in rows:
        if row["customer"].strip().lower() == name.lower():
            total = round(total + int(row["quantity"]) * float(row["price"]), 2)
    return total


def last_day(rows, name):
    days = [r["day"] for r in rows if r["customer"].strip().lower() == name.lower()]
    return sorted(days)[-1]


def favourite(rows, name):
    best = None
    for row in rows:
        if row["customer"].strip().lower() != name.lower():
            continue
        count = 0
        for other in rows:
            if other["customer"].strip().lower() == name.lower() and other["sku"] == row["sku"]:
                count += int(other["quantity"])
        if best is None or count > best[1]:
            best = (row["sku"], count)
    return best[0]


def main():
    rows = read(sys.argv[1])
    table = []
    for name in customers(rows):
        table.append((name, spent(rows, name), last_day(rows, name), favourite(rows, name)))
    table.sort(key=lambda line: -line[1])
    for name, total, day, sku in table:
        print(f"{name:<24}{total:>12.2f}  {day}  {sku}")


if __name__ == "__main__":
    main()
