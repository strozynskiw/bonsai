import csv
import sys


def main():
    people = {}
    with open(sys.argv[1], newline="", encoding="utf-8") as handle:
        for row in csv.DictReader(handle):
            name = row["customer"].strip()
            person = people.setdefault(name.lower(), [name, 0, "", {}])
            quantity = int(row["quantity"])
            # Rounded after every order, like the totals always were.
            person[1] = round(person[1] + quantity * float(row["price"]), 2)
            person[2] = max(person[2], row["day"])
            person[3][row["sku"]] = person[3].get(row["sku"], 0) + quantity
    for name, total, day, skus in sorted(people.values(), key=lambda person: -person[1]):
        # `max` keeps the first of equals, the one ordered first.
        print(f"{name:<24}{total:>12.2f}  {day}  {max(skus, key=skus.get)}")


if __name__ == "__main__":
    main()
