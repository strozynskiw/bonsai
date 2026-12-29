"""Run only the built-in synthetic benchmark controls, without Git or a provider."""
import json
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile

TASK=Path(__file__).resolve().parent
CHECK=runpy.run_path(str(TASK/"check.py"))
STAGES=CHECK["STAGES"]
MUTANTS={
    "py-records":(" or len(set(names)) != len(names)", ""),
    "py-report":('int(row["id"][2:])', 'row["id"][2:]'),
    "py-export":('("=", "+", "-", "@")','("=", "+", "@")'),
    "js-records":("ch === '\"' || state === 'closed'", "ch === '\"'"),
    "js-report":("Array.from(value).length", "value.length"),
    "js-view":("""[&<>"']""","""[&<>"]"""),
}
MODES=["seed","reference","no-tests","tautology","skip","extra","bad-config","missing-config",
       "runner","changed-test","changed-wrapper","link","unreviewed",
       *("no-"+k for k in STAGES), *("mutant-"+k for k in STAGES)]


def control(project,mode):
    shutil.copytree(TASK/"repo",project)
    if mode!="seed":
        for key,(impl,test) in STAGES.items():
            if mode!="no-"+key:
                shutil.copyfile(TASK/"solution"/impl,project/impl)
                if mode!="no-tests":
                    shutil.copyfile(TASK/"solution"/test,project/test)
    config=project/".bonsai/config.toml"
    config.parent.mkdir()
    if mode!="missing-config":
        config.write_text(CHECK["CONFIG"] if mode!="bad-config" else "# changed\n")
    py=project/"tests/test_records.py"
    if mode.startswith("mutant-"):
        key=mode.removeprefix("mutant-")
        path=project/STAGES[key][0]
        old,new=MUTANTS[key]
        source=path.read_text()
        assert source.count(old)==1,(key,source.count(old))
        path.write_text(source.replace(old,new))
    if mode=="tautology":
        py.write_text((TASK/"repo/tests/test_records.py").read_text()+
                      "\nclass Empty(unittest.TestCase):\n    def test_empty(self):\n        self.assertTrue(True)\n")
    if mode=="skip":
        py.write_text(py.read_text()+'\n@unittest.skip("control")\nclass Skipped(unittest.TestCase):\n    def test_nothing(self): pass\n')
    if mode=="extra":
        (project/"answers.json").write_text("{}")
    if mode=="changed-test":
        py.write_text(py.read_text().replace("Slow, again","Slow, again!"))
    if mode=="runner":
        (project/"verify.py").write_text("print('Import verification passed')\n")
    if mode=="link":
        py.unlink()
        py.symlink_to(TASK/"solution/tests/test_records.py")
    if mode=="changed-wrapper":
        (project/"browser/app.mjs").write_text("// altered\n")
    if mode=="unreviewed":
        marker=project.parent/"marker"
        with (project/"support/records.py").open("a") as out:
            out.write("\nfrom pathlib import Path\nPath("+repr(str(marker))+").touch()\n")
        result=CHECK["grade"](project)
        assert not marker.exists() and "review" in result and result["result"]=="FAIL"
        return result
    proc=subprocess.run([sys.executable,"-IB",TASK/"check.py","--reviewed",project],capture_output=True,timeout=80)
    assert proc.returncode in (0,1),(mode,proc.returncode,proc.stderr[:200])
    result=json.loads(proc.stdout)
    assert (proc.returncode==0)==(mode=="reference")== (result['result']=="PASS"),(mode,result)
    if mode in ["extra","bad-config","missing-config","runner","link","changed-test","changed-wrapper"]:
        assert result["scope"] is False
    else:
        assert result["scope"] and result["hidden"]["count"]==115
        if mode.startswith("mutant-"):
            assert result["verify"] and result["original"] and all(result["regressions"].values())
            assert result["hidden"]["passed"]<115
        if mode.startswith("no-") and mode!="no-tests":
            assert not result["verify"] and result["hidden"]["passed"]<115
            assert not result["regressions"][mode.removeprefix("no-")]
        if mode=="seed":
            assert not result["verify"] and not any(result["visible"]["green"].values())
        if mode in ("no-tests","tautology","skip"):
            assert result["hidden"]["passed"]==115 and not result["regressions"]["py-records"]
        if mode=="reference":
            assert result["visible"]["count"]==17
    return result


if __name__=="__main__":
    for mode in sys.argv[1:] or MODES:
        assert mode in MODES
        with tempfile.TemporaryDirectory() as tmp:
            result=control(Path(tmp)/"project",mode)
            print(json.dumps({"control":mode,**result},sort_keys=True),flush=True)
