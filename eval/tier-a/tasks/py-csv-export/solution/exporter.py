"""CSV export helpers."""


def _quote(field):
    if any(ch in field for ch in (",", '"', "\n", "\r")):
        return '"' + field.replace('"', '""') + '"'
    return field


def export_csv(rows, headers=None):
    """Serialize rows of cells into a comma-separated string (RFC 4180)."""

    def fmt(cell):
        return _quote("" if cell is None else str(cell))

    lines = []
    if headers is not None:
        lines.append(",".join(fmt(h) for h in headers))
    for row in rows:
        lines.append(",".join(fmt(cell) for cell in row))
    return "\n".join(lines)
