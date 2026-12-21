"""Generate the #248 synthetic log-reading probe. This makes no provider calls."""

import json
import random
import shutil
from pathlib import Path


def generate(root):
    fixture = root / "fixture"
    fixture.mkdir(parents=True, exist_ok=True)
    source = Path(__file__).parent / "suites/fixtures/context_continuity/brief.md"
    shutil.copyfile(source, fixture / "brief.md")
    rng = random.Random(248)
    expected = ["release=orchid-73", "channel=canary-28", "hold=region-46", "verify=ledger-91"]
    for n in range(1, 6):
        lines = [f"event {i} {rng.getrandbits(64):016x}" for i in range(270)]
        code = f"{rng.getrandbits(24):06x}"
        expected.append(code)
        lines.append(f"checkpoint {code}")
        (fixture / f"log{n}.txt").write_text("\n".join(lines) + "\n")
    (root / "suite.toml").write_text(f"""id = "live_context_248"
seed = 248
repetitions = 1

[budgets]
max_logical_turns = 12
max_provider_attempts = 15
max_duration_ms = 150000
max_reads_per_unchanged_path = 1

[[tasks]]
id = "live_brief"
fixture = "fixture"
disable_episodes = true
prompt = "Read brief.md first. Then inspect log1.txt through log5.txt, in order, one whole file per read tool call in separate turns (no parallel batches). Read each file exactly once. Use only read. Do not edit or use shell. Only after reviewing all logs, return the original four key=value pairs from the brief and the five checkpoint codes from the ends of the logs. No commentary."

[[tasks.graders]]
type = "changed-files"
exact = []

[[tasks.graders]]
type = "assertion"
contains = {json.dumps(expected)}
""")


if __name__ == "__main__":
    generate(Path("target/eval/context-live"))
