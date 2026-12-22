# External ACP reviews

Ask a local ACP v1 agent to inspect a patch from a trusted checkout. This
experimental command runs offline. It needs no Bonsai model key. It works on
macOS with `/usr/bin/sandbox-exec` and Linux with `/usr/bin/bwrap` and user
namespaces enabled. If isolation fails, the review stops.

Start with [Goose and a local model](#review-with-goose) for a second opinion
or [the Python reviewer](#working-example-without-a-model) for a predictable
test. Both examples use the experimental CLI and TUI in this source tree.
If your installed CLI doesn't recognize `review external`, build from the
repository root and put that binary first for this shell.

```sh
cargo build --locked
export PATH="$PWD/target/debug:$PATH"
```

## Try it

Run `/review external` in the TUI or `bonsai review external` in a shell to
list reviewers and see the operator configuration path. The default is
`~/.bonsai/reviewers.toml`. A process-level `BONSAI_HOME` overrides that
directory. A repository's `.env` and `.bonsai` settings cannot select a reviewer.

For a self-contained ACP program, add a table like this to that file.

```toml
[reviewers.local]
executable = "/absolute/path/to/offline-agent"
args = ["--acp"]
timeout_seconds = 60
```

Use a trusted executable outside the repository. Arguments are literal. Use
absolute paths, with no shell variables, tilde expansion or credentials.
An optional `runtime_dir` exposes one dedicated directory directly under
`$BONSAI_HOME/reviewers/` read-only. Keep only the reviewer's dependencies
or local model weights there. The approval code covers the directory path.
Check the files inside it yourself before approving a review.

## Review with Goose

Bonsai starts [`goose acp` over stdio](https://goose-docs.ai/docs/guides/goose-cli-commands/#acp).
The reviewer gets a fresh home directory with no saved Goose provider, API
keys or network access. A cloud provider or a local HTTP server such as
Ollama would need network access. This example uses
[Goose's built-in local inference](https://goose-docs.ai/blog/2026/04/24/use-goose-with-built-in-local-inference/)
and a GGUF file on disk.

### Prepare the offline reviewer

Tested on Apple silicon with the native [Goose CLI 1.64.0](https://github.com/aaif-goose/goose/releases/tag/v1.64.0).
Use a build that supports `goose local-models`. From the Bonsai source
directory, copy the native executable and the
[launcher](https://github.com/strozynskiw/bonsai/blob/master/examples/goose-review.sh)
into a dedicated folder outside your checkout. If `command -v goose` points
to an npm shim, substitute the path to the native binary.

```sh
goose --version
goose local-models --help
pkg="${BONSAI_HOME:-$HOME/.bonsai}/reviewers/goose"
mkdir -p "$pkg"
install -m 700 "$(command -v goose)" "$pkg/goose"
install -m 700 examples/goose-review.sh "$pkg/review.sh"
```

Place a compatible model at `$pkg/model.gguf`. For a small connection test,
the following downloads [Qwen3 0.6B Q8_0](https://huggingface.co/Qwen/Qwen3-0.6B-GGUF)
(about 610 MiB) and checks the file before installing it. This one-time
download happens **before** the offline review. Skip it if you already have
a model in place.

```sh
(
  set -eu
  cd "$pkg"
  curl -fL -o model.gguf.part \
    https://huggingface.co/Qwen/Qwen3-0.6B-GGUF/resolve/23749fefcc72300e3a2ad315e1317431b06b590a/Qwen3-0.6B-Q8_0.gguf
  echo '9465e63a22add5354d9bb4b99e90117043c7124007664907259bd16d043bb031  model.gguf.part' | shasum -a 256 -c -
  mv model.gguf.part model.gguf
)
```

The launcher sets `GOOSE_PROVIDER=local` and `GOOSE_MODEL` to the absolute
GGUF path, disables keyring access, selects CPU inference and runs
`goose acp`. It keeps the model and Goose binary read-only. Add this table
to the file shown by `bonsai review external`, replacing the directory in
both lines with the output of `printf '%s\n' "$pkg"`.

```toml
[reviewers.goose]
executable = "/Users/me/.bonsai/reviewers/goose/review.sh"
runtime_dir = "/Users/me/.bonsai/reviewers/goose"
timeout_seconds = 180
```

### Preview and approve a staged patch

Use your own staged changes or create this disposable repository in the
same shell to try a division-by-zero example.

```sh
review_repo=$(mktemp -d)
git -C "$review_repo" init -q
printf 'def average(total, count):\n    return total / count\n' > "$review_repo/example.py"
git -C "$review_repo" add example.py
cd "$review_repo"
```

Preview exactly what Goose would receive.

```sh
bonsai review external goose --scope staged --question "What happens when count is zero?"
```

Check the executable, runtime directory and redacted diff. If the contents
look right, replace `CODE` with the value from the preview. Keep the scope
and question identical.

```sh
bonsai review external goose --scope staged --approve CODE --question "What happens when count is zero?"
```

In the TUI, use the same two steps in a trusted workspace. The question
runs to the end of the line, so omit the shell quotes.

```text
/review external goose --scope staged --question What happens when count is zero?
/review external goose --scope staged --approve CODE --question What happens when count is zero?
```

Look for `External review · untrusted`. The small model returned
`[unlocated] No findings.` on one test with an unguarded division. A
completed review confirms the connection. Test the zero case separately.

| Symptom | What to check |
| --- | --- |
| `unknown reviewer` | Run `bonsai review external` and check its configuration path and the `[reviewers.goose]` table. |
| `external reviewer rejected session/new` | Point `executable` at the launcher. Bare `goose acp` cannot see your usual provider settings. |
| `external reviewer rejected session/prompt` | Check the GGUF path, local inference support and available memory. On macOS keep `GGML_METAL_DEVICES=0` in the launcher. |
| `approval does not match` | Preview again after changing the patch, launcher, configuration or question. |

## Working example without a model

The [sample reviewer](https://github.com/strozynskiw/bonsai/blob/master/examples/acp_reviewer.py) checks added lines for
merge markers and Python debugger stops. It uses Python 3.8+ and the standard
library. From the Bonsai source directory, run the following to install the
sample in your operator home.

```sh
dir="${BONSAI_HOME:-$HOME/.bonsai}/reviewers/check"
mkdir -p "$dir"
cp examples/acp_reviewer.py "$dir/"
printf 'Reviewer directory — %s\n' "$dir"
```

Add this table to `reviewers.toml`, replacing both directory paths with the
one printed above. Choose a Python installation accessible in the sandbox,
such as Homebrew Python under `/opt/homebrew/bin/python3` on Apple silicon
or `/usr/bin/python3` on Linux. Apple's developer tool shim needs access to
Xcode and won't work in this sandbox.

```toml
[reviewers.check]
executable = "/opt/homebrew/bin/python3"
runtime_dir = "/Users/me/.bonsai/reviewers/check"
args = ["-I", "/Users/me/.bonsai/reviewers/check/acp_reviewer.py"]
```

In a repository with changes, run the preview.

```sh
bonsai review external check --scope changes --question "Check for debugging leftovers"
```

Inspect the program, arguments, runtime directory and entire outbound text.
Redaction is best effort. If anything sensitive remains, stop here. Otherwise
repeat the command with the displayed code **before** `--question`.

```sh
bonsai review external check --scope changes --approve CODE --question "Check for debugging leftovers"
```

The same sequence in the TUI starts with
`/review external check --question Check for debugging leftovers`. Use the
arrow keys to scroll through the preview, then Esc to close it. Recall the
command and insert `--approve CODE` before the question. The TUI requires
a trusted workspace. The ordinary `/review` picker is unchanged.

## What leaves Bonsai

| Scope | Patch |
| --- | --- |
| `changes` (default) | Tracked worktree against HEAD, including staged changes |
| `staged` | Index against HEAD, also usable for the first commit |
| `last` | Last commit against its first parent, or the root commit |

Bonsai runs Git locally at the repository root. When local Git configuration
defines clean or process filters, use `staged` or `last` to review stored
blobs without running those helpers. Untracked files, submodule
contents, conversation history, MCP servers, tools and credentials are
excluded. The patch must be UTF-8 and at most 50 KiB. Stage a smaller change
if it is too large. A custom question takes the rest of the command, up to
2 KiB. The default asks about concrete bugs and regressions.

Approval binds the executable bytes, arguments, reviewer, workspace, scope,
question and patch. Changing them requires another preview. The code is a
repeatable content fingerprint. Anyone who can invoke the program can
request a preview, so keep the operator account and configuration private.

## What comes back

The reviewer gets one text prompt in a new disposable ACP session. It should
return one finding per line in the form `path:line: explanation`. Bonsai
checks those references against the new side of the submitted hunks and
re-reads the selected patch before displaying the result.

```text
[in diff] example.py:2: Interactive debugger can block unattended execution
[unmatched] example.py:999: Check this line
[unlocated] Some commentary
```

A changed or unreadable patch gives every line a `stale diff` label. An
`in diff` label only confirms a location. Review text stays in a transient
TUI report or CLI output. It cannot grant permissions, invoke tools, modify
the parent conversation, count as verification or apply fixes. Successful
CLI exit means a complete text response arrived, even when it contains
findings.

## Execution limits

- One review at a time per operator home. The timeout defaults to 60 seconds
  and can be set from 1 to 300. Ctrl+C cancels the request. Bonsai terminates
  the process group and removes its scratch directory.
- The reviewer runs with an empty working directory and HOME, a minimal
  environment, system runtime files and explicitly configured program files.
  Network access is disabled. ACP permission requests are cancelled, and
  filesystem and terminal requests are rejected. There is no authentication,
  session resume, service fallback or automatic delegation.
- ACP output is limited to 128 KiB per frame, 512 KiB total and 32 KiB of
  answer text. Malformed, incomplete and oversized responses fail without
  publishing partial findings. Spend is unknown. A hard session token or
  cost limit blocks external review.

Run `cargo test --locked --test acp_external --test acp_smoke` to exercise
both ACP directions without provider credentials.
