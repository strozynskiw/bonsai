class CouponExpired(Exception):
    pass


def discount(code, today):
    """Percent off. Codes look like XMAS10-2026-12-24."""
    if not code:
        return 0
    name, _, until = code.partition("-")
    if until and until < today:
        raise CouponExpired(code)
    return int("".join(ch for ch in name if ch.isdigit()) or 0)
