"""Text report that uses SampleStore."""

from metrics import SampleStore


def render_report(store: SampleStore) -> str:
    stats = store.stats()
    return f"n={stats['count']} mean={stats['mean']:.2f} min={stats['min']} max={stats['max']}"

