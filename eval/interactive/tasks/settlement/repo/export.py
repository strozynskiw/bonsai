"""Export a complete batch or reject it without partial output."""
import json
import sys

from billing.book import close
from billing.feed import normalize


def main():
    try:
        sales = close(normalize(json.load(sys.stdin)))
    except ValueError:
        print("invalid batch", file=sys.stderr)
        return 2
    print(json.dumps({"sales": sales}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
