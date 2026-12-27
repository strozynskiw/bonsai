from urllib.parse import parse_qsl


def decode(text):
    return parse_qsl(text.removeprefix("?"), keep_blank_values=True)
