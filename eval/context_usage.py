#!/usr/bin/env python3
"""Aggregate #248 telemetry from a read-only Bonsai database. No conversation data."""

import argparse
import json
import os
import sqlite3
from bisect import bisect_left
from collections import Counter, defaultdict
from contextlib import closing
from datetime import datetime, timezone
from pathlib import Path
from statistics import mean, median


def day(ms):
    return datetime.fromtimestamp(ms / 1000, timezone.utc).date().isoformat()


def percent(part, total):
    return round(100 * part / total, 3) if total else None


def measured(t):
    # The ledger can infer zero. Require explicit final-attempt counters.
    return (t["status"] == "reported" and (t["inputs"] or 0) > 0
            and t["reads"] is not None and 0 <= t["reads"] <= t["inputs"])


def totals(turns):
    cache = [t for t in turns if measured(t)]
    inputs = sum(t["inputs"] for t in cache)
    reads = sum(t["reads"] for t in cache)
    priced = [t for t in turns if t["cost"] is not None]
    paired = [t for t in priced if measured(t) and t["no_cache"] is not None]
    return {
        "turns": len(turns),
        "status": dict(Counter(t["status"] for t in turns)),
        "cache_measured": len(cache),
        "zero_reads": sum(t["reads"] == 0 for t in cache),
        "read_tokens": reads if cache else None,
        "measured_tokens": inputs if cache else None,
        "read_pct": percent(reads, inputs),
        "priced": len(priced),
        "usd": sum(t["cost"] for t in priced) / 1e6 if priced else None,
        "price_pairs": len(paired),
        "paired_usd": sum(t["cost"] for t in paired) / 1e6 if paired else None,
        "paired_no_cache_usd": sum(t["no_cache"] for t in paired) / 1e6 if paired else None,
    }


def windows(parents, events):
    """Match adjacent parent turns without skipping missing or interrupted turns."""
    for sid, turns in parents.items():
        times = [t["ts"] for t in turns]
        if any(a >= b for a, b in zip(times, times[1:])):
            continue  # ambiguous chronology
        for event in events[sid]:
            if event["reason"] != "automatic-compaction":
                continue
            i = bisect_left(times, event["ts"])
            if not 0 < i < len(turns) - 1:
                continue
            trio = turns[i-1:i+2]
            if trio[1]["rewrite"] != "compaction" or times[i] == event["ts"]:
                continue
            if sum(times[i-1] <= e["ts"] <= times[i+1] for e in events[sid]) != 1:
                continue
            if not all(measured(t) and t["outcome"] == "completed" for t in trio):
                continue
            if all(trio[0][key] and all(t[key] == trio[0][key] for t in trio)
                   for key in ("provider_id", "model", "route")):
                yield trio, event["ts"]


def comparison(trios):
    def share(t):
        return t["reads"] / t["inputs"]

    providers = Counter(a["provider_id"] for a, _, _ in trios)
    result = {
        "sessions": len({a["session_id"] for a, _, _ in trios}),
        "events": len(trios),
        "largest_provider_events": max(providers.values(), default=0),
        "lower_on_first": sum(share(b) < share(a) for a, b, _ in trios),
        "higher_on_second": sum(share(c) > share(b) for _, b, c in trios),
        "priced_trios": sum(all(t["cost"] is not None for t in trio) for trio in trios),
    }
    for label, rows in zip(("before", "first", "second"), zip(*trios)):
        result[label] = totals(rows)
    return result


def report(db):
    db.row_factory = sqlite3.Row
    sessions = db.execute("SELECT COUNT(*) FROM sessions WHERE kind='task'").fetchone()[0]
    events = defaultdict(list)
    for event in db.execute("""
        SELECT session_id, occurred_at_ms ts, repack_reason reason,
               before_tokens, after_tokens, summary_available,
               NULLIF(prefix_hash_before, '') != NULLIF(prefix_hash_after, '') changed
        FROM compaction_events JOIN sessions ON sessions.id = session_id
        WHERE sessions.kind = 'task'
    """):
        events[event["session_id"]].append(event)
    all_events = [e for group in events.values() for e in group]
    auto = [e for e in all_events if e["reason"] == "automatic-compaction"]
    counts = Counter(e["session_id"] for e in auto)
    peak = max(counts.values(), default=0)
    ratios = [e["after_tokens"] / e["before_tokens"] for e in auto if e["before_tokens"]]
    known = [e["changed"] for e in auto if e["changed"] is not None]

    # Only project counters from the last attempt. Never add retry or session
    # totals to turn costs. The two compaction-lane uses have different tags.
    rows = db.execute("""
        SELECT session_id, created_at_ms ts, lane_kind lane, rewrite_kind rewrite,
               usage_turns.provider_id, usage_turns.model, cache_route_fingerprint route,
               usage_turns.status, turn_cost_micros cost, usage_turns.no_cache_cost_micros no_cache,
               json_extract(provider_attempts_json, '$[#-1].outcome') outcome,
               json_extract(provider_attempts_json, '$[#-1].cache_read_input_tokens') reads,
               json_extract(provider_attempts_json, '$[#-1].cache_measured_input_tokens') inputs
        FROM usage_turns JOIN sessions ON sessions.id = session_id
        WHERE sessions.kind = 'task' ORDER BY session_id, seq
    """).fetchall()
    parents = defaultdict(list)
    summaries, cards = [], []
    for t in rows:
        if t["lane"] == "parent":
            parents[t["session_id"]].append(t)
        elif t["lane"] == "compaction":
            if t["rewrite"] == "compaction":
                summaries.append(t)
            elif t["rewrite"] == "none":
                cards.append(t)
    parent = [t for group in parents.values() for t in group]
    matched, nearby = [], []
    for trio, event_time in windows(parents, events):
        matched.append(trio)
        before = trio[0]
        nearby.extend(t for t in summaries if t["session_id"] == before["session_id"]
                      and before["ts"] < t["ts"] <= event_time)
    clean = [trio for trio in matched if trio[0]["rewrite"] == trio[2]["rewrite"] == "none"]
    last = max((t["ts"] for t in rows), default=None)
    recent = last - 30 * 86400000 if last is not None else None
    return {
        "usage_dates_utc": [day(min(t["ts"] for t in rows)), day(last)] if rows else None,
        "task_sessions": sessions,
        "with_parent": len(parents),
        "with_reported_parent": sum(any(t["status"] == "reported" for t in group)
                                    for group in parents.values()),
        "manual": sum(e["reason"] == "manual-compaction" for e in all_events),
        "unclassified": sum(e["reason"] not in ("manual-compaction", "automatic-compaction")
                            for e in all_events),
        "automatic": {
            "events": len(auto), "sessions": len(counts),
            "repeated_sessions": sum(n > 1 for n in counts.values()), "max_events": peak,
            "last_utc": day(max(e["ts"] for e in auto)) if auto else None,
            "summaries_available": sum(e["summary_available"] for e in auto),
            "known_prefix_pairs": len(known), "changed_prefixes": sum(known),
            "mean_retained_pct": round(100 * mean(ratios), 3) if ratios else None,
            "median_retained_pct": round(100 * median(ratios), 3) if ratios else None,
        },
        "last_30_days_to_latest_turn": {
            "parent_turns": sum(t["ts"] > recent for t in parent),
            "automatic": sum(recent < e["ts"] <= last for e in auto),
        } if rows else None,
        "all_lanes": totals(rows), "parent": totals(parent),
        "hidden_summaries": totals(summaries), "episode_cards": totals(cards),
        "summaries_between_before_and_matched_event": totals(nearby),
        "matched": comparison(matched),
        "no_adjacent_rewrite": comparison(clean),
        "excluding_busiest": comparison([w for w in matched if counts[w[0]["session_id"]] < peak]),
    }


def read_report(path):
    with closing(sqlite3.connect(path.resolve().as_uri() + "?mode=ro", uri=True)) as db:
        db.execute("PRAGMA query_only = ON")
        db.execute("BEGIN")
        return report(db)


if __name__ == "__main__":
    home = Path(os.environ.get("BONSAI_HOME") or Path.home() / ".bonsai")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--db", type=Path, default=home / "bonsai.db")
    print(json.dumps(read_report(parser.parse_args().db), indent=2))
