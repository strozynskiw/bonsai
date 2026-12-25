class TransientError(Exception):
    def __init__(self, message="", retry_after=None):
        super().__init__(message)
        self.retry_after = retry_after


def retry(call, sleep):
    raise NotImplementedError
