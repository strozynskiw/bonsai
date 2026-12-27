def decode(text):
    rows = []
    for line in text.splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        key, value = line.split("=", 1)
        if not key.strip():
            raise ValueError("empty key")
        rows.append((key.strip(), value.strip()))
    return rows
