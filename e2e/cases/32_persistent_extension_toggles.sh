#!/usr/bin/env bash
# Persistent MCP and skill toggles through the real managers.
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
# The first /mcp waits for a separate stdio process to finish initialization.
# Keep polling for the rendered state on loaded machines, without a fixed sleep.
E2E_ASSERT_TRIES=80
e2e_begin "32_persistent_extension_toggles"

mkdir -p "$E2E_HOME/workspace" "$E2E_BONSAI_HOME"
cd "$E2E_HOME/workspace"
cat > "$E2E_BONSAI_HOME/config.toml" <<EOF
schema_version = 1
[mcp.servers.regression]
transport = "stdio"
command = "$(command -v python3)"
args = ["$E2E_LIB_DIR/mock_subagent_provider.py", "--mcp"]
capabilities = ["read"]
EOF
for skill in alpha beta; do
  mkdir -p "$E2E_BONSAI_HOME/skills/$skill"
  printf '%s\n' '---' "name: $skill" "description: Test skill $skill" '---' 'Test body' > "$E2E_BONSAI_HOME/skills/$skill/SKILL.md"
done

tui_start 170 50 || e2e_done
tui_keys "/skills" Enter
# Column padding varies with the longest skill name in the catalog.
if wait_for '> alpha  +global' 5; then
  _pass "alpha is selected"
else
  _fail "alpha is not selected in the global skills"
fi
tui_keys Space
if wait_for '> alpha  +global · disabled' 5; then
  _pass "selection follows the disabled skill"
else
  _fail "the selected alpha row does not show global · disabled"
fi
tui_keys Space
if [[ -s "$E2E_BONSAI_HOME/skills/.disabled" ]]; then
  _fail "toggling the selected skill twice must clear the list"
fi
tui_keys Escape
tui_keys "/mcp" Enter
expect "mock server is connected" "regression  enabled"
tui_keys Space
expect "server is persistently disabled" "regression  disabled  persisted"
tui_keys r
expect "reload is rejected" "Failed to reload"
expect "reload preserves the disable" "regression  disabled  persisted"
tui_keys q
tx send-keys -t "$E2E_SESSION" "/quit" Enter
for _ in {1..60}; do
  tui_alive || break
  sleep 0.1
done
if tui_alive; then
  _fail "first launch did not exit"
  e2e_done
fi

tui_start 170 50 || e2e_done
tui_keys "/mcp" Enter
expect "restart honors the disable" "regression  disabled  persisted"
tui_keys Space
expect "enabling a startup-disabled server needs a restart" "reconnects on the next launch"
tui_keys Space
expect "disabling again updates the row without a handle" "regression  disabled  persisted"
grep -Fxq regression "$E2E_BONSAI_HOME/mcp.disabled" || _fail "second disable was not saved"
tui_keys q
tx send-keys -t "$E2E_SESSION" "/quit" Enter
for _ in {1..60}; do
  tui_alive || break
  sleep 0.1
done
if tui_alive; then
  _fail "second launch did not exit"
  e2e_done
fi

python3 - "$E2E_BONSAI_HOME/mcp.disabled" <<'PYTHON'
import pathlib, sys
pathlib.Path(sys.argv[1]).write_bytes(bytes([255]))
PYTHON
tui_start 170 50 || e2e_done
tui_keys "/mcp" Enter
expect "unreadable disable list leaves the app usable" "MCP Servers"
expect "disable-list failure is visible" "Failed to read MCP disable list"
expect "failure identifies the affected list" "mcp.disabled"
e2e_done
