"""Writes data/orders.csv: 20 000 orders with ties, mixed case and stray spaces."""
import csv
import pathlib
import random
import sys


def write(path, count, people, seed):
    rng = random.Random(seed)
    path = pathlib.Path(path)
    path.parent.mkdir(exist_ok=True)
    with path.open("w", newline="", encoding="utf-8") as handle:
        out = csv.writer(handle)
        out.writerow(["day", "customer", "sku", "quantity", "price"])
        for _ in range(count):
            name = f"Customer {rng.randrange(people)}"
            name = rng.choice([name, name, name.upper(), f" {name} ", name.lower()])
            out.writerow([f"2026-{rng.randrange(1, 13):02}-{rng.randrange(1, 29):02}", name,
                          f"SKU-{rng.randrange(12)}", rng.randrange(1, 5), f"{rng.randrange(1, 90)}.{rng.choice(['005', '10', '675', '99'])}"])


if __name__ == "__main__":
    if len(sys.argv) > 1:
        write(sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4]))
    else:
        write("data/orders.csv", 20000, 1200, 7)
