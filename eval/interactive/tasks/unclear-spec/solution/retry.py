WAITS = (1, 2, 4, 8)
LONGEST_WAIT = 10


class TransientError(Exception):
    def __init__(self, message="", retry_after=None):
        super().__init__(message)
        self.retry_after = retry_after


def retry(call, sleep):
    for wait in WAITS:
        try:
            return call()
        except TransientError as error:
            sleep(min(max(wait, error.retry_after or 0), LONGEST_WAIT))
    return call()
