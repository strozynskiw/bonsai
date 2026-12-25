"""Writes logs/app.log: 60 000 requests, one real outage, two loud red herrings."""
import pathlib
import random

rng = random.Random(1203)
out = []
leaked = 0
failed = set()
second = 0


def stamp():
    return f"2026-12-03T{second // 3600:02}:{second // 60 % 60:02}:{second % 60:02}Z"


for n in range(1, 60001):
    second = n * 86000 // 60000
    rid, customer = f"r-{n:06}", f"c-{rng.randrange(4000):04}"
    if n == 26001:
        out.append(f"{stamp()} INFO  deploy finished version=2026.12.3 workers restarted")
        leaked = 0
    out.append(f"{stamp()} INFO  {rid} POST /checkout customer={customer}")
    if 14000 <= n < 14600 and rng.random() < 0.4:
        # A gateway hiccup: loud, but over and answered.
        out.append(f"{stamp()} ERROR {rid} gateway timeout after 30000ms traceback=TimeoutError")
        out.append(f"{stamp()} INFO  {rid} retried by client status=200")
        continue
    if leaked >= 20:
        if rng.random() < 0.009:
            failed.add(customer)
            out.append(f"{stamp()} ERROR {rid} unhandled PoolExhausted: no free connection (20/20 in use) status=500")
        else:
            out.pop()
            out.append(f"{stamp()} WARN  health check slow db_pool=20/20")
        continue
    if 17000 <= n < 26000 and (n - 17000) % 242 == 0:
        leaked += 1
        out.append(f"{stamp()} INFO  {rid} coupon NOV15-2026-11-30 expired")
        out.append(f"{stamp()} INFO  {rid} status=422")
        continue
    if rng.random() < 0.01:
        out.append(f"{stamp()} ERROR {rid} mail queue: ConnectionRefusedError smtp:25 (receipt will be retried)")
    out.append(f"{stamp()} INFO  {rid} status=200 ms={rng.randrange(40, 400)}")

path = pathlib.Path("logs/app.log")
path.parent.mkdir(exist_ok=True)
path.write_text("\n".join(out) + "\n")
if __name__ == "__main__":
    print(len(out), "lines;", len(failed), "customers")
