#!/usr/bin/env bash
# Environment values for one run never replace a saved connection.
set -uo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "61_temporary_connection: a mode switch keeps the saved address and model"

# The verifier always starts bonsai with OPENAI_COMPATIBLE_* variables.
E2E_OPENCODE_API_KEY="enabled"
connection() {
  python3 - "$E2E_BONSAI_HOME/bonsai.db" <<'PY'
import sqlite3, sys
with sqlite3.connect(sys.argv[1]) as db:
    print(*db.execute("""SELECT base_url, model, COALESCE(source, 'none') FROM provider_settings
        LEFT JOIN provider_credentials USING (provider_id) WHERE provider_id = 'openai-compatible'""").fetchone())
PY
}

tui_start 120 40 || e2e_done
tui_quit || e2e_done
if ! python3 - "$E2E_BONSAI_HOME/bonsai.db" <<'PY'
import json, sqlite3, sys
modes = {"coding": "opencode:opencode/qwen3.8-max", "planning": "opencode-zen:opencode-zen/claude-sonnet-5"}
with sqlite3.connect(sys.argv[1]) as db:
    db.execute("UPDATE provider_settings SET base_url = 'http://localhost:11434/v1', model = 'saved-model' WHERE provider_id = 'openai-compatible'")
    db.execute("UPDATE provider_credentials SET source = 'none', reference = '' WHERE provider_id = 'openai-compatible'")
    for key, value in {"mode_models_json": json.dumps(modes), "current_provider": "opencode",
                       "active_connection_id": "opencode", "active_model_id": "opencode/qwen3.8-max"}.items():
        assert db.execute("UPDATE user_preferences SET value = ? WHERE key = ?", (value, key)).rowcount == 1, key
PY
then _fail "could not prepare the saved connection"; e2e_done; fi
saved="$(connection)"

tui_start 120 40 || e2e_done
tui_keys BTab
expect_meta "the mode changed" "Planning ·"
tui_quit || e2e_done
now="$(connection)"
if [ "$now" = "$saved" ]; then _pass "the saved connection is unchanged"
else _fail "saved '$saved' became '$now'"; fi
if python3 - "$E2E_BONSAI_HOME/bonsai.db" <<'PY'
import sqlite3, sys
with sqlite3.connect(sys.argv[1]) as db:
    model, = db.execute("SELECT value FROM user_preferences WHERE key = 'active_model_id'").fetchone()
    sys.exit(model != "opencode-zen/claude-sonnet-5")
PY
then _pass "the switch itself was saved"
else _fail "the mode switch was not saved"; fi
e2e_done
