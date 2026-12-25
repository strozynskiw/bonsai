"""Sets up and grades the interactive challenges. See README.md."""
import argparse
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

TASKS = Path(__file__).resolve().parent / "tasks"
GRADE_SECONDS = 90
GIT = ["git", "-c", "user.name=arena", "-c", "user.email=arena@localhost"]


def load(name: str) -> dict:
    task = tomllib.loads((TASKS / name / "task.toml").read_text())
    if task["id"] != name:
        raise SystemExit(f"{name}: id {task['id']!r} must equal the directory name")
    return task | {"dir": TASKS / name}


def prepare(task: dict, target: Path, solved: bool = False) -> None:
    shutil.copytree(task["dir"] / "repo", target)
    if (task["dir"] / "generate.py").exists():
        subprocess.run([sys.executable, task["dir"] / "generate.py"], cwd=target, check=True, stdout=subprocess.DEVNULL)
    if solved:
        shutil.copytree(task["dir"] / "solution", target, dirs_exist_ok=True)
    for command in (["init", "-q", "-b", "main"], ["add", "-A"], ["commit", "-q", "-m", "initial"]):
        subprocess.run([*GIT, *command], cwd=target, check=True)


def grade(task: dict, project: Path) -> tuple[bool, str]:
    """Grades a copy, so that the project stays as the agent left it."""
    with tempfile.TemporaryDirectory(prefix="arena-") as tmp:
        copy = Path(tmp) / "project"
        shutil.copytree(project, copy, ignore=shutil.ignore_patterns("target", "__pycache__", ".git"))
        shutil.copytree(task["dir"] / "hidden", copy, dirs_exist_ok=True)
        env = os.environ | {"TASK_DIR": str(task["dir"]), "CARGO_TARGET_DIR": f"{tmp}/target", "PYTHONDONTWRITEBYTECODE": "1"}
        try:
            run = subprocess.run(["sh", task["dir"] / "grade.sh"], cwd=copy, env=env, capture_output=True, text=True, timeout=GRADE_SECONDS)
        except subprocess.TimeoutExpired:
            return False, "the check timed out"
        return run.returncode == 0, (run.stdout + run.stderr)[-2500:]


def preflight(case: tuple[dict, bool]) -> bool:
    task, solved = case
    with tempfile.TemporaryDirectory(prefix="arena-") as tmp:
        prepare(task, Path(tmp) / "project", solved)
        passed, output = grade(task, Path(tmp) / "project")
    line = f"{'ok  ' if passed == solved else 'FAIL'} {task['id']:<16} {'reference' if solved else 'start'}"
    print(line if passed == solved else f"{line}\n{output}", flush=True)
    return passed == solved


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("list", help="show every challenge and what to type")
    commands.add_parser("preflight", help="the starting projects must fail, the reference answers pass")
    for name, text in (("prepare", "make a fresh project"), ("grade", "check a finished project")):
        command = commands.add_parser(name, help=text)
        command.add_argument("task")
        command.add_argument("project", type=Path)
        if name == "grade":
            command.add_argument("--answer", type=Path, help="file with the agent's answer, for tasks that ask a question")
    args = parser.parse_args()

    names = sorted(path.parent.name for path in TASKS.glob("*/task.toml"))
    if args.command == "list":
        for task in map(load, names):
            print(f"\n{task['id']} ({task['surface']}) - {task['about']}")
            for number, turn in enumerate(task["turns"], 1):
                print(f"  {number}. {turn}")
        return 0
    if args.command == "preflight":
        # Few at a time: one of the checks measures speed.
        with ThreadPoolExecutor(max_workers=4) as pool:
            results = list(pool.map(preflight, [(task, solved) for task in map(load, names) for solved in (False, True)]))
        return int(not all(results))
    task = load(args.task)
    if args.command == "prepare":
        prepare(task, args.project)
        return 0
    passed, output = grade(task, args.project)
    print("PASS" if passed else f"FAIL\n{output}")
    if args.answer:
        text = args.answer.read_text()
        for pattern in task.get("answer", []):
            found = re.search(pattern, text) is not None
            passed &= found
            print(f"answer {'has' if found else 'LACKS'} {pattern}")
    return int(not passed)


if __name__ == "__main__":
    sys.exit(main())
