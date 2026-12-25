class PoolExhausted(Exception):
    pass


class Pool:
    """Database connections, handed out one per request."""

    def __init__(self, size=20):
        self.size = size
        self.in_use = 0

    def acquire(self):
        if self.in_use >= self.size:
            raise PoolExhausted(f"no free connection ({self.in_use}/{self.size} in use)")
        self.in_use += 1
        return object()

    def release(self, connection):
        self.in_use -= 1
