"""Plain-text invoice formatter."""


def format_header(invoice: dict) -> list[str]:
    return [
        "=" * 48,
        f"INVOICE #{invoice['number']}",
        "=" * 48,
        f"Date:       {invoice['date']}",
        f"Customer:   {invoice['customer']}",
    ]


def format_items(invoice: dict) -> tuple[list[str], float]:
    lines = [
        "-" * 48,
        f"{'Item':<30}{'Qty':>6}{'Price':>12}",
        "-" * 48,
    ]
    subtotal = 0.0
    for item in invoice["items"]:
        name = item["name"]
        qty = item["qty"]
        unit = item["unit_price"]
        line_total = qty * unit
        subtotal += line_total
        lines.append(f"{name:<30}{qty:>6}{line_total:>12.2f}")
    lines.append("-" * 48)
    return lines, subtotal


def format_total(invoice: dict, subtotal: float) -> list[str]:
    tax = subtotal * invoice["tax_rate"]
    total = subtotal + tax
    return [
        f"{'Subtotal':<36}{subtotal:>12.2f}",
        f"{'Tax':<36}{tax:>12.2f}",
        f"{'Total':<36}{total:>12.2f}",
        "=" * 48,
    ]


def format_invoice(invoice: dict) -> str:
    """Render an invoice dict as fixed-width plain text."""
    lines = []
    lines.extend(format_header(invoice))
    item_lines, subtotal = format_items(invoice)
    lines.extend(item_lines)
    lines.extend(format_total(invoice, subtotal))
    return "\n".join(lines) + "\n"
