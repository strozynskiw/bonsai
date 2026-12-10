"""Running statistics over a stream of numeric samples."""


class SampleStore:
    def __init__(self) -> None:
        self._values: list[float] = []
        self._cache: dict | None = None

    def add(self, value: float) -> None:
        self._values.append(value)
        self._cache = None

    def stats(self) -> dict:
        """Return count/mean/min/max for all samples added so far."""
        if self._cache is None:
            self._cache = self._compute()
        return dict(self._cache)

    def _compute(self) -> dict:
        if not self._values:
            return {"count": 0, "mean": 0.0, "min": None, "max": None}
        return {
            "count": len(self._values),
            "mean": sum(self._values) / len(self._values),
            "min": min(self._values),
            "max": max(self._values),
        }
