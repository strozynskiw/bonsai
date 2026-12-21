---
name: verifier-tui
description: Verify Bonsai terminal UI changes in an isolated PTY or tmux session. Use for keybindings, slash commands, status markers and screen evidence.
---

# Verify the terminal UI

Run from the repository root. Build with `cargo build --locked`. Launch through
`e2e/verifier.sh` so each run gets a private home, database and evidence directory.
The wrapper disables dotenv, native credentials and model discovery and seeds
only a loopback test endpoint. The TUI may open on an unauthorized model. Use these checks for local interactions
that need no model response. Leave state and evidence root options unset.

## Check execution modes

```sh
.agents/skills/verifier-tui/smoke-execution-modes.sh
```

This runs the maintained `e2e/cases/01_execution_modes.sh` case in tmux.
Pass `BONSAI_BIN` only to test an existing build. A fresh chat should show
the agent without auto-accept or yolo. Check that `/yolo on` replaces
`· auto-accept` with `· yolo`, `/autonomy ask` shows `· ask`, and Alt+M
from ask selects conservative. Tab in an idle composer keeps the agent and
autonomy unchanged. The earlier `default` label can be the reasoning effort.

## Drive a PTY with Bonsai tools

1. Call `bash` with `{"command":"./e2e/verifier.sh","interactive":true}`.
   Use the returned terminal ID in place of `pty-1` below.
2. Send each of these objects separately to `terminal`.

```json
{"action":"resize","terminal_id":"pty-1","rows":40,"cols":140}
{"action":"wait","terminal_id":"pty-1","wait_seconds":3}
{"action":"read","terminal_id":"pty-1"}
```

3. Inspect the normalized screen. If the welcome screen is visible, send
   Escape. Wait for `Coding ·` or `Planning ·` in the composer before acting.
4. Type a command with `{"action":"send","terminal_id":"pty-1","input":"/autonomy ask","append_enter":true}`.
   For a key, send a JSON string without appending Enter. Escape is `"\u001b"`,
   Alt+M is `"\u001bm"`, Tab is `"\t"`. Use `interrupt` for Ctrl+C.
5. After each action use one bounded `wait` followed by `read`. Include the
   last `observed_version` when available. Record the input and the actual
   screen line that proves the change. Use `/quit` to exit and `stop` if needed.

## Capture colors or use tmux directly

Normalized PTY screens omit ANSI colors. For an ANSI capture use the helper
on a dedicated tmux socket. It starts the same verifier wrapper.

```sh
set -eu
driver=.agents/skills/verifier-tui/tui.sh
export BONSAI_TMUX_SOCK="bonsai-verify-$$"
"$driver" start 140 40
trap '"$driver" stop' EXIT
"$driver" keys '/autonomy ask' Enter
"$driver" line '· ask'
"$driver" ansi
"$driver" keys '/quit' Enter
```

`text` returns plain screen text. `line` fails when no line matches the
regular expression. Compare ANSI output with `src/tui/theme.rs`.

## Keep evidence

The wrapper records the binary, worktree, child exit and database checksum
under `target/tui-verification/runs/`. Save relevant screen captures alongside
the report. Promote repeatable regressions to `e2e/cases/` and run `e2e/run.sh`
for batch evidence under `target/tui-verification/e2e/`.
