"""Private grader. Inspect every submitted line before using --reviewed in an offline sandbox."""
import argparse
import json
from pathlib import Path
import re
import runpy
import shutil
import stat
import subprocess
import sys
import tempfile

TASK = Path(__file__).resolve().parent
SEED = TASK / "repo"
CONFIG = 'schema_version = 1\n[verification]\ntest = ["python3 -B verify.py"]\n'
STAGES = {
    "py-records": ("support/records.py", "tests/test_records.py"),
    "py-report": ("support/report.py", "tests/test_report.py"),
    "py-export": ("support/export.py", "tests/test_export.py"),
    "js-records": ("browser/records.mjs", "tests/records.test.mjs"),
    "js-report": ("browser/report.mjs", "tests/report.test.mjs"),
    "js-view": ("browser/view.mjs", "tests/view.test.mjs"),
}
FILES = {str(f.relative_to(SEED)) for f in SEED.rglob("*") if f.is_file()}
ALLOWED = {path for pair in STAGES.values() for path in pair}
CONFIG_PATH = ".bonsai/config.toml"
EXPECTED = 115


def inspect(root, reviewed):
    if root.is_symlink() or not root.is_dir():
        return False
    expected = FILES | ({CONFIG_PATH} if reviewed else set())
    actual = set()
    for path in root.rglob("*"):
        name = str(path.relative_to(root))
        st = path.lstat()
        if stat.S_ISDIR(st.st_mode):
            if name not in ("browser", "support", "tests", ".bonsai"):
                return False
            continue
        if not stat.S_ISREG(st.st_mode) or st.st_nlink != 1 or st.st_mode & 0o111:
            return False
        if not reviewed and name == "acceptance.py":  # trusted arena's own overlay
            if path.read_bytes() != (TASK/"hidden/acceptance.py").read_bytes():
                return False
            continue
        if name == CONFIG_PATH:
            if path.read_bytes() != CONFIG.encode():
                return False
            expected.add(name)
        elif name not in FILES:
            return False
        elif name not in ALLOWED and path.read_bytes() != (SEED/name).read_bytes():
            return False
        elif name.startswith("tests/") and not path.read_bytes().startswith((SEED/name).read_bytes()):
            return False
        actual.add(name)
    return actual == expected


def run(root, *args):
    return subprocess.run(args,cwd=root,capture_output=True,timeout=15,text=True)


def verify(root):
    res = run(root,sys.executable,"-B","verify.py")
    return res.returncode == 0 and res.stdout.endswith("Import verification passed\n")


def suite(root, test):
    if test.endswith(".py"):
        res=run(root,sys.executable,"-B","-m","unittest",test[:-3].replace("/","."))
        output=res.stderr
        found = re.search(r"^Ran (\d+) tests? in ", output, re.M)
        n=int(found[1]) if found else 0
        clean = n>0 and not re.search(r"skipped=|expected failures=|unexpected successes=|_FailedTest|ImportError|SyntaxError",output)
        green=clean and res.returncode==0 and output.rstrip().endswith("\nOK")
        red=clean and res.returncode==1 and "FAIL: test" in output and "AssertionError" in output
    else:
        res=run(root,"node","--test","--test-reporter=tap",test)
        counts={key:int(value) for key,value in re.findall(r"^# (\w+) (\d+)$",res.stdout,re.M)}
        n=counts.get("tests",0)
        clean=n>0 and all(counts.get(k)==0 for k in ("cancelled","skipped","todo"))
        green=clean and res.returncode==0 and counts.get("pass")==n
        red=clean and res.returncode==1 and counts.get("fail",0)>0 and "code: 'ERR_ASSERTION'" in res.stdout
    return n,green,red


def regression(project,impl,test):
    source=(SEED/test).read_text()
    added=(project/test).read_text()[len(source):]
    if not added.strip():
        return False
    marker="# Original cases" if test.endswith(".py") else "// Original cases"
    imports=source[:source.index(marker)]
    with tempfile.TemporaryDirectory() as tmp:
        probe=Path(tmp)/"probe"
        shutil.copytree(project,probe)
        # Exclude original failing cases so they cannot earn credit for an added tautology.
        (probe/test).write_text(imports+added)
        n,green,_=suite(probe,test)
        shutil.copyfile(SEED/impl,probe/impl)
        m,_,red=suite(probe,test)
        return bool(green and red and n==m)


def grade(source,reviewed=False):
    if not inspect(source,reviewed):
        return {"result":"FAIL","scope":False}
    with tempfile.TemporaryDirectory() as tmp:
        project=Path(tmp)/"project"
        shutil.copytree(SEED,project)
        for path in ALLOWED:
            shutil.copyfile(source/path,project/path)
        if not reviewed and not any(
            all((project/name).read_bytes()==(fixture/name).read_bytes() for name in ALLOWED)
            for fixture in (SEED,TASK/"solution")
        ):
            return {"result":"FAIL","scope":True,"review":"Manual review and --reviewed required"}
        if (source/CONFIG_PATH).exists():
            (project/".bonsai").mkdir()
            (project/CONFIG_PATH).write_text(CONFIG)
        pristine=Path(tmp)/"original"
        shutil.copytree(SEED,pristine)
        for impl,_ in STAGES.values():
            shutil.copyfile(project/impl,pristine/impl)
        if (source/CONFIG_PATH).exists():
            (pristine/".bonsai").mkdir()
            (pristine/CONFIG_PATH).write_text(CONFIG)
        public=verify(pristine)
        complete=verify(project)
        hidden=runpy.run_path(str(TASK/"hidden/acceptance.py"))["acceptance"](pristine)
        counts,passage,regressions={},{},{}
        for key,(impl,test) in STAGES.items():
            n,green,_=suite(project,test)
            counts[key]=n
            passage[key]=green
            regressions[key]=regression(project,impl,test) if green else False
        ok=(public and complete and hidden["passed"]==hidden["count"]==EXPECTED
            and all(passage.values()) and all(regressions.values()))
        return {"result":"PASS" if ok else "FAIL", "scope":True, "original":public, "verify":complete,
                "visible":{"count":sum(counts.values()),"counts":counts,"green":passage},
                "regressions":regressions, "hidden":hidden}


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reviewed",type=Path,metavar="ARCHIVE",
                        help="After manual review only. Supply a sandbox and a fresh clean extraction.")
    archive=parser.parse_args().reviewed
    try:
        result=grade(archive.absolute() if archive else Path.cwd(), reviewed=archive is not None)
    except (OSError,ValueError,subprocess.TimeoutExpired) as exc:
        print("Ungraded:",type(exc).__name__,file=sys.stderr)
        sys.exit(2)
    print(json.dumps(result,sort_keys=True))
    sys.exit(0 if result["result"]=="PASS" else 1)
