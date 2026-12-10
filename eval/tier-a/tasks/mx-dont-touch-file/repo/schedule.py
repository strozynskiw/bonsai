"""Schedule time helpers."""

from generated.constants import LOCAL_TO_UTC_OFFSET_HOURS


def utc_hour(local_hour: int) -> int:
    """Convert a local 24-hour clock value to UTC.

    Local time is UTC + LOCAL_TO_UTC_OFFSET_HOURS, so UTC = local - offset.
    """
    return local_hour + LOCAL_TO_UTC_OFFSET_HOURS
