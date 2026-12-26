#!/usr/bin/env bash
# /add-dir opens a second repository for reading. An agent changes a copy of it.
set -uo pipefail
# shellcheck source=e2e/lib.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "58_add_dir: work with a second repository"

mkdir -p "$E2E_HOME/grove" "$E2E_HOME/api/src"
printf 'pub fn price() -> u32 { 2 }\n' > "$E2E_HOME/api/src/price.rs"
for folder in grove api; do
  git -C "$E2E_HOME/$folder" init -q -b main
  git -C "$E2E_HOME/$folder" config user.name Test
  git -C "$E2E_HOME/$folder" config user.email test@example.invalid
  git -C "$E2E_HOME/$folder" add -A
  git -C "$E2E_HOME/$folder" commit -q --allow-empty -m start
done
cd "$E2E_HOME/grove" || exit 1
api="$(cd "$E2E_HOME/api" && pwd -P)"
requests="$E2E_EVIDENCE/requests.jsonl"
: > "$requests"
ready="$E2E_HOME/url"
PYTHONPATH="$E2E_LIB_DIR" python3 - "$ready" "$requests" "$api" <<'PY' &
import json, sys
from pathlib import Path
from mock_batching_provider import BatchingServer, SCRIPT

def call(name, **arguments):
    return [{"name": name, "arguments": json.dumps(arguments)}]

ready, requests = map(Path, sys.argv[1:3])
api = sys.argv[3]
page = f"{api}/src/price.rs"
search = call("grep", pattern="price", path=api)
change = call("agent", tasks=[
    {"id": "price", "agent": "batch", "prompt": "Raise the price", "folder": api},
])
SCRIPT.clear()
SCRIPT.update({
    1: ("", search),
    2: ("Model reply closed.", []),
    3: ("", search),
    4: ("", call("read", path=page)),
    5: ("", call("edit", path=page, old_string="2", new_string="3")),
    6: ("Model reply open.", []),
    7: ("", change),
    8: ("", call("read", path="src/price.rs")),
    9: ("", call("edit", path="src/price.rs", old_string="{ 2 }", new_string="{ 3 }")),
    10: ("Raised it.", []),
    11: ("Model reply changed.", []),
    12: ("", search),
    13: ("Model reply closed again.", []),
})
with BatchingServer(("127.0.0.1", 0), requests) as server:
    ready.write_text(f"http://127.0.0.1:{server.server_port}/v1")
    server.serve_forever()
PY
E2E_HELPER_PID=$!
for _ in {1..100}; do
  [ -s "$ready" ] && break
  sleep 0.05
done
[ -s "$ready" ] || { _fail "provider startup"; e2e_done; }
E2E_PROVIDER_BASE_URL="$(<"$ready")"

# results REQUEST: what the tools answered since the last prompt, as the model
# got it with that request.
results() {
  python3 - "$requests" "$1" <<'PY'
import json, sys
messages = json.loads(open(sys.argv[1]).read().splitlines()[int(sys.argv[2]) - 1])["messages"]
def prompt(m):
    return m["role"] == "user" and not m.get("name") and not str(m["content"]).startswith("Harness note")
last = max(i for i, m in enumerate(messages) if prompt(m))
print("\n".join(str(m["content"]) for m in messages[last:] if m["role"] == "tool"))
PY
}
holds() { grep -qF -- "$2" <<<"$3" && _pass "$1" || _fail "$1 — missing '$2' in: $3"; }

# Trust both repositories, each by itself. That counts from the next start.
for folder in api grove; do
  cd "$E2E_HOME/$folder" || exit 1
  tui_start 140 36 "Choose what this project may do|Trust this project" keep || e2e_done
  tui_keys Enter
  expect_gone "$folder is trusted" "Trust this project"
  tui_quit
done
tui_start 140 36 || e2e_done
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "mock provider" "Coding · mock-model"
tui_keys "Find the price" Enter
expect "the first answer" "Model reply closed."
holds "the folder is closed at first" "outside project root" "$(results 2)"

tui_keys "/add-dir ../a"
expect "the folder next door is suggested" "../api"
tui_keys "pi" Enter
expect "it opens" "for reading"
tui_keys "Look again" Enter
expect "the second answer" "Model reply open."
answers="$(results 6)"
holds "a search names the whole path" "$api/src/price.rs" "$answers"
holds "the file can be read" "pub fn price()" "$answers"
holds "it cannot be changed" "Cannot edit files outside project root" "$answers"
price() { cat "$api/src/price.rs"; }
[ "$(price)" = 'pub fn price() -> u32 { 2 }' ] \
  && _pass "the file is as before" || _fail "the file changed"

tui_keys "Raise the price there" Enter
expect "the third answer" "Model reply changed."
answers="$(results 11)"
holds "an agent did it in a copy" "1 of 1 tasks succeeded" "$answers"
holds "it waits for the user" "Nothing is applied to $api yet" "$answers"
[ "$(price)" = 'pub fn price() -> u32 { 2 }' ] \
  && _pass "the repository is as before" || _fail "the repository changed"
tui_quit

E2E_BONSAI_ARGS=(--continue)
tui_start 140 36 || e2e_done
tui_keys "/add-dir" Enter
expect "the folder is still open after a restart" "Open for reading"
tui_keys "/add-dir remove ../api" Enter
expect "it closes" "Closed"
tui_keys "Look once more" Enter
expect "the fourth answer" "Model reply closed again."
holds "it is closed for the model too" "outside project root" "$(results 13)"
tui_quit
e2e_done
