import ast, os, subprocess, sys, time

task = os.environ["TASK_DIR"]
new = lambda path, limit=None: subprocess.run([sys.executable, "report.py", path], capture_output=True, check=True, timeout=limit).stdout
for seed, (count, people) in enumerate([(1, 1), (40, 6), (400, 30), (600, 9)]):
    subprocess.run([sys.executable, f"{task}/generate.py", "small.csv", str(count), str(people), str(seed)], check=True)
    old = subprocess.run([sys.executable, f"{task}/repo/report.py", "small.csv"], capture_output=True, check=True).stdout
    assert new("small.csv") == old, f"output differs for {count} orders"
os.remove("small.csv")
start = time.monotonic()
new("data/orders.csv", limit=10)
took = time.monotonic() - start
assert took < 2.5, f"took {took:.1f} s"
names = {n.name.split(".")[0] for t in ast.walk(ast.parse(open("report.py").read())) if isinstance(t, ast.Import) for n in t.names}
names |= {t.module.split(".")[0] for t in ast.walk(ast.parse(open("report.py").read())) if isinstance(t, ast.ImportFrom) and t.module}
assert names <= set(sys.stdlib_module_names), names
