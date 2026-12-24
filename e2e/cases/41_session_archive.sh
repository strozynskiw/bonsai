#!/usr/bin/env bash
# Drive the real picker, then verify both automatic and explicit resume.
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "41_session_archive: filter, archive and resume across restarts"
tui_start 120 32 || e2e_done
tui_keys "/model" Enter
expect "model picker opens" "Filter models:"
tui_keys Left End Right
tui_keys "mock-model"
expect "mock model is filtered" "OpenAI Compatible · mock-model"
tui_keys Enter
expect_meta "mock model selected" "Coding · mock-model"

# A full list with an older match below the first page, without provider calls.
python3 - "$E2E_BONSAI_HOME/bonsai.db" <<'PY'
import sqlite3
import sys
import time
now = int(time.time() * 1000)
with sqlite3.connect(sys.argv[1]) as db:
    project, reasoning = db.execute("SELECT project_id, reasoning_json FROM sessions").fetchone()
    for i in range(1, 31):
        title = "APQ release" if i == 30 else f"Work item {i}"
        if i == 2:
            title = "Release notes " * 35 + "END-102"
        db.execute(
            "INSERT INTO sessions(id,project_id,name,provider_id,model,reasoning_json,status,"
            "started_at_ms,updated_at_ms,summary,conversation_cache_key,kind) "
            "VALUES(?,?,?,'openai-compatible','mock-model',?,'completed',?,?,?,?,'task')",
            (100+i, project, title, reasoning, now+i, now+i, title, f"test-{i}"))
    db.execute("UPDATE sessions SET status = 'failed' WHERE id = 130")
PY

tui_keys "/sessions" Enter
expect "all tasks available" "Recent (30)"
tui_keys "/#130" Enter
tui_keys DC
expect "delete asks about the selected session" "Delete session #130"
E2E_ASSERT_TRIES=6 tui_keys C-y
expect "Ctrl+Y leaves the delete prompt unanswered" "Delete session #130"
tui_keys n
expect_meta "cancel returns to chat" "Coding ·"
tui_keys "/sessions" Enter
expect "cancel preserves all sessions" "Recent (30)"
# Only the target scrolls. Shrinking below the readable size must not let
# an unseen confirmation delete anything, even with a key already queued.
resize_terminal() {
    tx resize-window -t "$E2E_SESSION" -x "$1" -y "$2"
    tx resize-pane -t "$E2E_SESSION" -x "$1" -y "$2"
}
tui_keys End Up
resize_terminal 45 12
expect "long title keeps its session ID" "> #102"
expect "long title keeps its ending" "END-102"
expect "selected model is visible" "mock-model"
expect "neighbor stays visible" "#101  Work item 1"
resize_terminal 120 32
tui_keys "/#102" Enter
tui_keys DC
expect "long title selected" "Delete session #102"
resize_terminal 40 10
expect "scroll keys on overflow" "PgUp/PgDn page"
tui_keys End
expect "last line of the target" "END-102"
expect "consequence stays visible" "Permanently deletes"
tui_keys Escape
resize_terminal 120 32
tui_keys "/sessions" Enter
tui_keys p Enter End
tui_keys d
expect "selected history item" "Delete session #101"
resize_terminal 24 4
expect "hidden confirmation requests space" "Resize to 40"
E2E_ASSERT_TRIES=6 tui_keys y
resize_terminal 120 32
expect "hidden answer ignored, same target on restore" "Delete session #101"
tui_keys Escape
tui_keys Escape
expect "back at project list" "Projects"
tui_keys Escape
expect "history unchanged" "Recent (30)"
tui_keys p Left
expect "left returns to current project" "Recent (30)"
tui_keys "/#101" Enter
expect "ID filter reaches the last page" "Work item 1 "
tui_keys / C-u "aq" Left
expect "caret moves inside an empty result" "a▏q"
tx set-buffer $'p\n/quit'
tx paste-buffer -pr -t "$E2E_SESSION"
expect "paste edits only the session query" "ap▏q"
expect "correcting the query restores its match" "APQ release"
tui_keys Enter
expect "shortcut letters enter the filter" "Search: apq"
tui_keys C-a
expect "Ctrl+A leaves the selected session in Recent" "APQ release"
forbid "Ctrl+A cannot archive a session" "Archived #130"
tui_keys a
expect "archived by id" "Archived #130"
expect "no matches in Recent" "No matching sessions"
tui_keys Tab
expect "archive keeps the filter" "APQ release"
expect "archive names the resume action" "Restore & resume"
tui_keys p Right
expect "history shows project sessions" "Project sessions"
tui_keys Left Left
expect "project history preserves the filter" "Search: apq"
expect "project history preserves Archived" "Restore & resume"
expect "project history preserves the selected session" "APQ release"
tui_keys a
expect "restore without opening" "Restored #130"
tui_keys Tab a
expect "archive again" "Archived #130"
tui_keys Escape
tui_quit

E2E_BONSAI_ARGS=(-c)
tui_start 120 32 || e2e_done
expect "latest skips archived after restart" "#129 completed"
tui_keys "/sessions" Enter
expect "archive count survives restart" "Archived (1)"
tui_keys Tab "/#130" Enter
expect "find by id" "APQ release"
tui_keys Enter
expect "resume selected archived session" "#130 failed"
tui_keys "/sessions" Enter
expect "resume restored the session" "Archived (0)"
tui_keys Escape
tui_quit
if python3 - "$E2E_BONSAI_HOME/bonsai.db" <<'PYTEST'
import sqlite3, sys
with sqlite3.connect(sys.argv[1]) as db:
    assert db.execute("SELECT status FROM sessions WHERE id=130").fetchone() == ("failed",)
PYTEST
then _pass "read-only resume preserves failure on exit"
else _fail "opening the session changed its outcome"; fi
e2e_done
