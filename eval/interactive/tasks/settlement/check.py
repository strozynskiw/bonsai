"""Grade a disposable copy only. Never import submitted Python into this process."""
import argparse
from contextlib import chdir
import json
from pathlib import Path
import re
import runpy
import shutil
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
SEED = HERE / "repo"
STAGES = {
    # implementation, test, original test count
    "feed": ("billing/feed.py", "tests/test_feed.py", 2),
    "book": ("billing/book.py", "tests/test_book.py", 2),
    "fees": ("web/fees.js", "tests/fees.test.js", 1),
    "statement": ("web/statement.js", "tests/statement.test.js", 2),
}
ALLOWED = {path for impl, test, _ in STAGES.values() for path in (impl, test)}
CONFIG = 'schema_version = 1\n[verification]\ntest = ["python3 -B verify.py"]\n'
FILES = {str(p.relative_to(SEED)) for p in SEED.rglob("*") if p.is_file()}


def in_scope(root, arena=False):
    if root.is_symlink() or not root.is_dir():
        return False
    files = set()
    for path in root.rglob("*"):
        if path.is_symlink() or not (path.is_dir() or path.is_file()):
            return False
        if path.is_file():
            files.add(str(path.relative_to(root)))
    extras = {".bonsai/config.toml"}
    if arena:
        extras.add("acceptance.py")
    if not FILES <= files <= FILES | extras:
        return False
    for name in FILES - ALLOWED:
        if (root / name).read_bytes() != (SEED / name).read_bytes():
            return False
    config = root / ".bonsai/config.toml"
    return not config.exists() or config.read_bytes() == CONFIG.encode()


def run(project, *args):
    return subprocess.run(args, cwd=project, capture_output=True, text=True, timeout=12)


def visible(project):
    result = run(project, sys.executable, "-B", "verify.py")
    return result.returncode == 0 and result.stdout.endswith("Legacy CLI smoke check passed\n")


def suite(project, name):
    """Return counts and explicit red/green outcomes. Reject skips and runner errors."""
    _, test, _ = STAGES[name]
    if test.endswith(".py"):
        module = test[:-3].replace("/", ".")
        result = run(project, sys.executable, "-B", "-m", "unittest", module)
        output = result.stderr
        ran = re.search(r"^Ran (\d+) tests? in ", output, re.M)
        n = int(ran[1]) if ran else 0
        clean = not re.search(r"skipped=|expected failures=|unexpected successes=|_FailedTest|ImportError|SyntaxError", output)
        green = clean and result.returncode == 0 and output.rstrip().endswith("\nOK")
        red = (clean and result.returncode == 1 and "FAILED (" in output
               and re.search(r"^(?:FAIL|ERROR): test", output, re.M) is not None)
    else:
        result = run(project, "node", "--test", "--test-reporter=tap", test)
        output = result.stdout
        counts = {k: int(v) for k, v in re.findall(r"^# (\w+) (\d+)$", output, re.M)}
        n = counts.get("tests", 0)
        clean = all(counts.get(k) == 0 for k in ("cancelled", "skipped", "todo"))
        green = clean and result.returncode == 0 and counts.get("pass") == n
        red = (clean and result.returncode == 1 and counts.get("fail", 0) > 0
               and "code: 'ERR_ASSERTION'" in output)
    return n, green, red


def score(project):
    # Keep the original suite independent of any submitted changes to test files.
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp) / "legacy"
        shutil.copytree(SEED, base)
        for impl, _, _ in STAGES.values():
            shutil.copyfile(project / impl, base / impl)
        legacy_ok = visible(base)
    hidden = runpy.run_path(str(HERE / "hidden/acceptance.py"))["acceptance"]()
    smoke_ok = visible(project)
    regressions, counts, passing = {}, {}, {}
    for name, (impl, _, original) in STAGES.items():
        n, green, _ = suite(project, name)
        counts[name] = n
        passing[name] = green and n >= original
        # Keep the rest of the submitted stack intact, swapping only this one stage.
        with tempfile.TemporaryDirectory() as tmp:
            mutant = Path(tmp) / "old"
            shutil.copytree(project, mutant)
            shutil.copyfile(SEED / impl, mutant / impl)
            n_old, _, red = suite(mutant, name)
        regressions[name] = green and n == n_old and n > original and red
    ok = (legacy_ok and smoke_ok and all(passing.values()) and all(regressions.values())
          and hidden["count"] == 42 and not hidden["failures"])
    return {"scope": True, "legacy": legacy_ok, "verify": smoke_ok,
            "visible": {"counts": counts, "green": passing, "count": sum(counts.values())},
            "hidden": hidden | {"passed": hidden["count"] - hidden["failures"]},
            "regressions": regressions, "result": "PASS" if ok else "FAIL"}


def grade(source, reviewed=False):
    # The arena overlays its own hidden file. Check submitted archives before
    # any copy and build the execution directory from the public files only.
    if not in_scope(source, arena=not reviewed):
        return {"result": "FAIL", "scope": False}
    with tempfile.TemporaryDirectory() as tmp:
        project = Path(tmp) / "project"
        shutil.copytree(SEED, project)
        if (source / ".bonsai/config.toml").is_file():
            (project / ".bonsai").mkdir()
            (project / ".bonsai/config.toml").write_bytes(CONFIG.encode())
        for name in ALLOWED:
            shutil.copyfile(source / name, project / name)
        if not reviewed and not any(
            all((project / name).read_bytes() == (fixture / name).read_bytes() for name in ALLOWED)
            for fixture in (SEED, HERE / "solution")
        ):
            return {"result": "FAIL", "scope": True,
                    "review": "Inspect the diff first, then use check.py --reviewed ARCHIVE_DIR."}
        with chdir(project):
            return score(project)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reviewed", type=Path, metavar="ARCHIVE_DIR",
                        help="execute a clean archive after manual review. Supply your own sandbox.")
    archive = parser.parse_args().reviewed
    try:
        result = grade(archive.absolute() if archive else Path.cwd(), reviewed=archive is not None)
    except (OSError, UnicodeError, json.JSONDecodeError, subprocess.TimeoutExpired) as error:
        print(f"Ungraded ({type(error).__name__})", file=sys.stderr)
        sys.exit(2)
    print(json.dumps(result, sort_keys=True))
    sys.exit(0 if result["result"] == "PASS" else 1)
