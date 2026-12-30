#!/usr/bin/env bash
set -uo pipefail
# shellcheck source=e2e/lib.sh
source "$(cd "$(dirname "$0")/.." && pwd)/lib.sh"
e2e_begin "46_inspect_workspace: Git snapshot in a temporary project"
mkdir -p "$E2E_HOME/grove/src"
cd "$E2E_HOME/grove" || exit 1
git init -q -b feature/inspector
echo 'fn main() {}' > src/main.rs
git add src/main.rs
echo '// next' >> src/main.rs
echo 'notes' > 'team notes.md'
tui_start 104 26 "Welcome to Bonsai" keep || e2e_done
expect "setup offers trust" "> Trust this workspace"
tui_keys "Keep this draft" Enter
expect "typing does not grant trust" "> Trust this workspace"
tui_keys Enter
expect "trust recorded" "Workspace trusted."
expect_input "trust keeps the draft" "Keep this draft"
tui_keys F9
cp .git/index "$E2E_HOME/index.before"
tui_keys g
expect "snapshot has staged and unstaged changes" "AM  src/main.rs"
expect "untracked path" "team notes.md"
if cmp -s .git/index "$E2E_HOME/index.before"; then
  _pass "inspection leaves the index unchanged"
else
  _fail "inspection updated the index"
fi
git add 'team notes.md'
tui_keys g
expect "refresh shows a staged path" "A   team notes.md"
tui_keys Escape
tui_keys Escape
expect_input "draft survives" "Keep this draft"
tui_keys C-u
tui_quit || e2e_done
tui_start 104 26 || e2e_done
tui_keys F9 g
expect "trust also survives restart" "AM  src/main.rs"
tui_keys Escape
tui_keys Escape
tui_quit || e2e_done

mkdir "$E2E_HOME/other"
cd "$E2E_HOME/other" || exit 1
git init -q -b other
tui_start 104 26 "Trust this project" keep || e2e_done
tui_keys Down Enter
expect_gone "restriction recorded" "Trust this project"
tui_keys F9 g
expect "other project remains restricted" "Restricted workspace"
tui_keys Escape
tui_keys Escape
tui_quit
e2e_done
