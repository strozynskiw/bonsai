#!/usr/bin/env python3
"""Time to the first relevant failure: focused tests against the full suite.

Builds a workspace of 12 packages, plants one failure at a time, and runs both
commands from the same warm state. The focused command tests the changed
package and everything that uses it, like the check Bonsai runs first after an
edit (`src/verification/focus.rs`). Takes about two minutes and needs only
Cargo. Close other programs that use the processor.

    scripts/measure-focused-tests.py
"""

import json
import os
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

# What each package uses, and how long its tests take in milliseconds.
PACKAGES = {
    "core": ([], 300),
    "text": ([], 300),
    "store": (["core"], 800),
    "auth": (["core", "text"], 500),
    "api": (["store", "auth"], 1000),
    "web": (["api"], 1500),
    "cli": (["api"], 500),
    "mail": (["text"], 500),
    "report": (["store"], 800),
    "image": ([], 2000),
    "search": (["text"], 1000),
    "jobs": (["mail"], 800),
}
# The package that changes, and the one whose test fails because of it.
SEEDS = [
    ("web", "web"),
    ("cli", "cli"),
    ("api", "web"),
    ("auth", "api"),
    ("store", "report"),
    ("text", "search"),
    ("mail", "jobs"),
    ("search", "search"),
    ("core", "cli"),
    ("report", "report"),
]
CARGO_TEST = ["cargo", "test", "--offline"]


def reached(changed: str) -> list[str]:
    """`changed` and every package that uses it, directly or through others."""
    found = {changed}
    while more := {
        name for name, (uses, _) in PACKAGES.items() if found & set(uses)
    } - found:
        found |= more
    return sorted(found)


def value(name: str) -> int:
    return 1 + sum(value(used) for used in PACKAGES[name][0])


def source(name: str, *, added: int = 0, tested: int = 0) -> str:
    """The library of `name`. `added` changes what it returns, and `tested`
    what its own test expects."""
    uses, millis = PACKAGES[name]
    total = " + ".join([f"p_{used}::value()" for used in uses] + [str(1 + added)])
    # Something to compile, so that a build is not free.
    filler = "\n".join(
        f"pub fn f{i}(x: u64) -> u64 {{ x.wrapping_mul({i + 3}).rotate_left({i % 60}) }}"
        for i in range(300)
    )
    return f"""{filler}
pub fn value() -> u64 {{ {total} }}
#[cfg(test)]
mod tests {{
    #[test]
    fn works() {{
        std::thread::sleep(std::time::Duration::from_millis({millis}));
        assert_eq!(super::value(), {value(name) + tested});
    }}
}}
"""


def write_workspace(root: Path) -> None:
    (root / "Cargo.toml").write_text(
        '[workspace]\nresolver = "2"\nmembers = ["crates/*"]\n'
    )
    for name, (uses, _) in PACKAGES.items():
        folder = root / "crates" / name
        (folder / "src").mkdir(parents=True)
        dependencies = "".join(f'p-{used} = {{ path = "../{used}" }}\n' for used in uses)
        (folder / "Cargo.toml").write_text(
            f'[package]\nname = "p-{name}"\nversion = "0.1.0"\nedition = "2021"\n'
            f"[dependencies]\n{dependencies}"
        )
        (folder / "src/lib.rs").write_text(source(name))


def build(root: Path) -> None:
    subprocess.run([*CARGO_TEST, "--no-run", "-q"], cwd=root, check=True)


def first_failure(root: Path, packages: list[str]) -> float:
    """Seconds until a failed test shows. Raises when none does."""
    chosen = [word for name in packages for word in ("-p", f"p-{name}")]
    start = time.monotonic()
    first = None
    with subprocess.Popen(
        [*CARGO_TEST, *chosen],
        cwd=root,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        env={**os.environ, "CARGO_INCREMENTAL": "0"},
    ) as process:
        for line in process.stdout:
            if first is None and "FAILED" in line:
                first = time.monotonic() - start
    if first is None:
        raise RuntimeError(f"no failure with {chosen or 'the full suite'}")
    return first


def main() -> None:
    focused, full = [], []
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        write_workspace(root)
        for changed, fails in SEEDS:
            library = root / "crates" / changed / "src/lib.rs"
            # A change that breaks another package adapts its own test.
            broken = source(changed, added=1, tested=int(fails != changed))
            for times, packages in ((focused, reached(changed)), (full, [])):
                library.write_text(source(changed))
                build(root)
                library.write_text(broken)
                times.append(first_failure(root, packages))
            library.write_text(source(changed))
            print(
                f"{changed:7} breaks {fails:7} focused {focused[-1]:5.1f} s"
                f"   full {full[-1]:5.1f} s",
                flush=True,
            )
    medians = statistics.median(focused), statistics.median(full)
    print(
        json.dumps(
            {
                "failures": len(SEEDS),
                "median_focused_secs": round(medians[0], 2),
                "median_full_secs": round(medians[1], 2),
                "reduction": round(1 - medians[0] / medians[1], 3),
            }
        )
    )


if __name__ == "__main__":
    main()
