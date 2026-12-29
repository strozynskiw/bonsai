"""Read a single import from standard input."""
import argparse
import json
import sys

from support import export, records, report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("format", choices=("csv", "jsonl"))
    parser.add_argument("--unresolved", action="store_true")
    args = parser.parse_args()
    try:
        source = sys.stdin.buffer.read().decode("utf-8")
        result = report.build(records.parse(args.format, source))
    except ValueError as exc:
        print(str(exc), file=sys.stderr)
        return 2
    if args.unresolved:
        sys.stdout.write(export.unresolved(result))
    else:
        print(json.dumps(result, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
