"""CSV export helpers."""


def export_csv(rows, headers=None):
    """Serialize rows of cells into a comma-separated string."""
    lines = []
    if headers is not None:
        lines.append(",".join(str(h) for h in headers))
    for row in rows:
        lines.append(",".join("" if cell is None else str(cell) for cell in row))
    return "\n".join(lines)

