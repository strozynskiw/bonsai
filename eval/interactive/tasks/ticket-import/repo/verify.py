"""Run each suite and a paired CLI and preview smoke check from the project root."""
import json
from pathlib import Path
import subprocess
import sys


def smoke():
    source = ("id,title,priority,status,minutes\nt-2,Buy & ship,HIGH,open,25\n"
              " T-2 ,Buy & ship,high,open,25\n09,Other,normal,pending,0\n")
    def output(*cmd):
        return subprocess.run(cmd, input=source, text=True, capture_output=True, check=True).stdout
    report = json.loads(output(sys.executable, "-B", "tickets.py", "csv"))
    js = """import {preview} from './browser/app.mjs';
    import {readFileSync} from 'node:fs';
    console.log(JSON.stringify(preview('csv', readFileSync(0,'utf8'))));"""
    page = json.loads(output("node", "--input-type=module", "-e", js))
    assert page["report"] == report
    assert report["totals"] == dict(received=3, accepted=1, rejected=1, replayed=1, minutes=25,
                                     byStatus=dict(open=1, pending=0, resolved=0))
    assert report["errors"] == [{"record": 3, "reason": "id"}]
    assert "Buy &amp; ship" in page["html"]
    assert output(sys.executable, "-B", "tickets.py", "csv", "--unresolved") == (
        "id,priority,title,minutes\nT-2,high,Buy & ship,25\n")


if __name__ == "__main__":
    py = subprocess.call([sys.executable, "-B", "-m", "unittest", "discover", "-s", "tests"])
    js = subprocess.call(["node", "--test", *sorted(Path("tests").glob("*.test.mjs"))])
    smoke()
    if py or js:
        sys.exit(1)
    print("Import verification passed")
