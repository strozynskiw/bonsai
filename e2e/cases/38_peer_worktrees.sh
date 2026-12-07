#!/usr/bin/env bash
# The live peer picker distinguishes an isolated peer from a checkout peer.
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "38_peer_worktrees: stable placement in the peer picker"
tui_start 160 45 'Coding ·' || e2e_done

python3 - "$E2E_BONSAI_HOME/bonsai.db" <<'PY' &
import sqlite3
import sys
import time

with sqlite3.connect(sys.argv[1], timeout=10) as db:
    project, provider, model, reasoning, root = db.execute(
        "SELECT s.project_id,s.provider_id,s.model,s.reasoning_json,p.path "
        "FROM sessions s JOIN projects p ON p.id=s.project_id ORDER BY s.id DESC LIMIT 1"
    ).fetchone()
    peers = []
    for title, execution_root in [("checkout-peer", root), ("isolated-peer", root + "/isolated")]:
        now = int(time.time() * 1000)
        peer = db.execute(
            "INSERT INTO sessions(project_id,name,provider_id,model,reasoning_json,status,"
            "started_at_ms,updated_at_ms,summary,last_heartbeat_ms,busy,conversation_cache_key,peer_execution_root) "
            "VALUES(?,?,?,?,?,'active',?,?,?,?,1,?,?) RETURNING id",
            (project,title,provider,model,reasoning,now,now,title,now,"e2e-"+title,execution_root)
        ).fetchone()[0]
        peers.append(peer)
    db.commit()
    while True:
        db.executemany("UPDATE sessions SET last_heartbeat_ms=? WHERE id=?",
                       [(int(time.time() * 1000), peer) for peer in peers])
        db.commit()
        time.sleep(1)
PY
E2E_HELPER_PID=$!
tui_keys "/peers" Enter
expect "isolated peer is marked" "working (own worktree)"
expect "checkout peer is visible" "checkout-peer"
expect "isolated title is visible" "isolated-peer"
tui_keys Escape
tui_quit
e2e_done
