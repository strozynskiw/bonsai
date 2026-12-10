"""Plain-text invoice formatter."""


def format_invoice(invoice: dict) -> str:
    """Render an invoice dict as fixed-width plain text."""
    lines = []
    lines.append("=" * 48)
    lines.append(f"INVOICE #{invoice['number']}")
    lines.append("=" * 48)
    lines.append(f"Date:       {invoice['date']}")
    lines.append(f"Customer:   {invoice['customer']}")
    lines.append("-" * 48)
    lines.append(f"{'Item':<30}{'Qty':>6}{'Price':>12}")
    lines.append("-" * 48)
    subtotal = 0.0
    for item in invoice["items"]:
        name = item["name"]
        qty = item["qty"]
        unit = item["unit_price"]
        line_total = qty * unit
        subtotal += line_total
        lines.append(f"{name:<30}{qty:>6}{line_total:>12.2f}")
    lines.append("-" * 48)
    tax = subtotal * invoice["tax_rate"]
    total = subtotal + tax
    lines.append(f"{'Subtotal':<36}{subtotal:>12.2f}")
    lines.append(f"{'Tax':<36}{tax:>12.2f}")
    lines.append(f"{'Total':<36}{total:>12.2f}")
    lines.append("=" * 48)
    return "\n".join(lines) + "\n"

