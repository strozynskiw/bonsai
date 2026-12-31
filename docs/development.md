# Development

How to build, test, and extend bonsai. [`AGENTS.md`](../AGENTS.md) is the
working guide for coding agents in this repository (style, commit
conventions, project-specific patterns) — this page is the human-oriented
companion and does not repeat all of it.

## Build, test, lint

Current stable Rust (1.98 or newer), edition 2024, no toolchain pin:

```sh
cargo fmt --all
cargo clippy --all-targets --all-features -- -D warnings
cargo test --locked
cargo build --release --locked
```

While editing, run the unit tests with `scripts/quick-test.sh [FILTER]`. Its
`quick` profile skips optimization and compiles incrementally, so a rebuild
after a small edit takes seconds instead of minutes. The first build compiles
every dependency once more, and the cache in `target/quick` takes several
gigabytes; delete that folder at any time. Bonsai's quick package omits debug
information explicitly, so it does not inherit the ordinary test profile's
line tables. Use `cargo test --locked FILTER` when you need those backtraces.

Add `--all` to run the integration tests too. That is enough before a commit,
because CI runs every test again with the normal settings.

CI is split. `.github/workflows/rust.yml` runs `cargo check --locked
--all-targets` and `cargo test --locked` on every push, plus the
migration-immutability guards and a tmux TUI-isolation job. Formatting,
clippy, the mock release-gating evals, the install smoke, and the release
build run in `.github/workflows/release.yml` on a tag, where the build must
succeed under `RUSTFLAGS=-D warnings`. The pre-commit hook below only guards
migrations.
`unsafe_code` is denied crate-wide (scoped, documented waivers only);
`dbg!` is a hard clippy error.

The desktop app is a separate crate in `desktop/` with its own lockfile;
`rust.yml` lints, tests and builds it on Linux and macOS. Pull requests skip
packaging. On master and manual runs, one macOS runner checks the app and
then tests the installer. Linux packaging waits for that job to finish and
requires both native apps to pass.

`cargo run -- ui` builds the desktop app and runs
it on the current folder in one step, and `cargo run -- web` opens the same UI
in a browser ([desktop.md](desktop.md#develop)).

Cargo also compiles the browser assets: `build.rs` minifies local JavaScript
bindings, validates literal module imports and embeds deterministic gzip copies.
No Node.js, npm or separate frontend build is required to build or install
Bonsai. Edit the readable modules in `src/server/ui/assets/` and rebuild in any
profile. The build requires the embedded assets to total less than 165,000 gzip
bytes.
With Node.js 20+ and Python 3 installed, check both source and compiled modules:

```sh
bash .agents/skills/verifier-web/checks/run.sh
bash .agents/skills/verifier-web/checks/compiled.sh
```

The compiled check discovers Cargo's actual output directory, exercises the
asset compiler's rejection and determinism cases, and runs the same module
checks on the bytes the app embeds. CI runs both checks and explicitly selects
current stable Rust before Cargo work.

### Browser startup comparison

Pass a Bonsai binary and the two compiled `out/ui` directories from Cargo.
Use Node.js 20+, Chrome and the verifier's existing Playwright setup. Set
`BONSAI_PLAYWRIGHT_MODULE` to the installed package path when needed.

```sh
node .agents/skills/verifier-web/checks/startup.cjs "$BONSAI_BIN" \
  "$CONTROL_UI" "$CANDIDATE_UI" > startup.json
```

The check starts a fresh mock workspace, loads the same saved chat using
each bundle, and measures the time to the second animation frame after the
reply and composer are ready. It reports both encoded and decoded asset
sizes and alternates the order across eight cold pairs per desktop, narrow
and CPU-throttled narrow viewport. Run it on a quiet machine before
approving materially larger UI payloads. Treat the results as a comparison
on that host and transcript. This check is outside the CI timing gates.

The completed chat fold measured 157,447 to 158,074 gzip bytes and 512,154
to 513,940 identity bytes. Across 48 cold loads on one Apple M4 host with
Chrome 159, median paired ready-frame changes were −3.15 ms at 1440 px,
−0.05 ms at 390 px and +2.55 ms at 390 px with 4× CPU slowdown. A second
48-load run measured +1.90, −0.85 and +26.85 ms, respectively. All profiles
included both faster and slower pairs. The test reuses one running local
server and one mock transcript. CLI startup, physical phones and the
native desktop window have separate checks.

For CSS cleanups that must preserve the design, the optional
[live appearance checks](../.agents/skills/verifier-web/checks/visual.md) compare
an explicit accepted stylesheet with the built app across desktop/phone, theme
and density variants. Browser tooling is installed separately from Bonsai.

Enable the pre-commit hook once per clone — it refuses a commit that edits an
already-released migration (it does not run rustfmt or clippy):

```sh
git config core.hooksPath .githooks
```

Most tests are inline `#[cfg(test)]` modules next to the code. The top-level
`tests/` directory holds the layers that need a real binary:
`server_preview.rs` (launches `bonsai serve` against an isolated HOME/DB and
raises approvals through the Python example client), `acp_smoke.rs` (drives
`bonsai acp` over stdio as an editor would, against a mock provider),
`surface_smoke.rs`, and
`performance_baseline.rs` (`--ignored`; the release workflow measures it per
target). The crate is binary-only, so inline test filters run as
`cargo test --bin bonsai <filter>`. Use
`crate::tool::test_utils::TestFixture` for tool tests — it provides a temp
project root, a drained interaction channel, and a `ReadTracker`.

Other test layers:

- **Eval harness** — `bonsai eval --mode mock --json` runs the deterministic
  release-gating suites through the real agent path; see [Eval](eval.md).
- **e2e/** — tmux-driven smoke tests of the real TUI binary
  (`e2e/run.sh`), no network and no real keys; they catch wiring bugs unit
  tests can't.

## Adding a tool

1. New file `src/tool/<name>.rs` implementing the `Tool` trait: `name`,
   `description`, `parameters_schema` (use the builders in
   `src/tool/schema.rs`), a mandatory `effect_policy`, and `execute`.
2. Add its descriptor to the profile table (`src/tool/profile.rs`) and
   register it in `src/bootstrap.rs` against the right registries —
   coding, planning, smol, and/or the subagent grant set. Wire order is
   byte-stable; append thoughtfully.
3. Classify it for parallel batching in `tool_call_accesses`
   (`src/agent/batching.rs`): `ReadPath`, `WritePath`, `GlobalWrite`, or
   `Independent`. **Add a unit test for the classification** — the batching
   tests are the spec.
4. Use `ToolOutput::Edit` for anything that mutates a file (the TUI shows a
   diff card), and `ToolOutput::untrusted_context` for any external
   content.
5. If it mutates the workspace, go through `FileMutationContext` /
   `ActionPlan` so read-before-write, hooks, locks, and authorization apply.

## Adding a provider

The common case is **config, not code** — see
[Providers](providers.md#custom-connections-and-endpoints):

1. **Existing transport** (`openai-chat` / `anthropic-messages` /
   `codex-responses`): add a `[[connections]]` block to
   `models/builtin/connections.toml` (id, display name, auth kind,
   transport, base URL, env var names, default model, endpoint path, token
   counter). The catalog picks it up; models/pricing come from models.dev;
   `/authorize` and `/model` work automatically.
2. **New wire transport** (a genuinely different wire format): add a
   `Protocol` variant (`src/provider/metadata.rs`), a `ProviderFactory` +
   `Provider` in `src/provider/<id>.rs`, wire the dispatch arms in
   `CatalogProviderFactory` (`src/provider/registry.rs`), and add the
   factory to `default_registry()`. Reuse `provider/sse.rs` — per-provider
   SSE parsers are forbidden. The `Provider` trait takes a
   `CancellationToken`; honor it.
3. Authorization goes through `ProviderFactory::authorize(AuthInput)`;
   `session/` needs no edits — env-var names come from the connection spec.

Vendor wire quirks belong on the connection entry (`prompt_cache`,
`reasoning_content_echo`, `usage_frame_ends_stream`, …) with a comment
naming the failure they accommodate — capabilities set anywhere else are
inert.

Keep `models/builtin/*.toml` aligned with models.dev and live provider
listings (`scripts/update-model-catalog.sh` helps); startup logs warn on
drift unless a target is `pinned`.

## Extending other surfaces

| Surface | Recipe |
| --- | --- |
| Slash command | add metadata to `src/commands/metadata.rs` (single source of truth for name/usage/surface/busy behavior) + a handler in `src/commands/handlers/common.rs` (shared) or the TUI dispatch |
| Skill / custom agent / theme | drop files in the [resource directories](configuration.md#resource-directories) — no source changes |
| Hook / MCP server | config only — see [Hooks](hooks.md), [MCP](mcp.md) |
| Eval task | fixture + `[[tasks]]` + graders — see [Eval](eval.md#adding-a-task) |

Extensibility work must declare its boundary: namespace, trust boundary,
timeout, permission needs, and batching/access policy. Unknown external
tools default to serialized execution and explicit permission gates.

## Invariants to respect

- **Untrusted content stays data** — external content goes through
  `ToolOutput::untrusted_context`; never invent a parallel framing path.
  The regression test is `src/agent/tests/web_injection.rs`.
- **Tools never print** — return `ToolOutput`; the sink renders.
- **Secrets never enter SQLite** — store references, redact at boundaries.
- **Byte-stable prompt prefixes** — registries, indices, and the repo map
  are deliberately deterministic; changes that reorder them break provider
  caches. Model-quirk accommodations carry comments naming the failure
  pattern; don't "simplify" them away.
- **Errors keep their detail** — the malformed-tool-arguments path (tool
  name + required fields + bad payload + parse error) is the bar.
- Don't hand-edit `Cargo.lock` (CI is `--locked`); don't add async runtimes
  beyond tokio; don't add a `lib.rs`.

## Releasing

```sh
scripts/release.sh 0.2.0-rc.1 --no-push
```

The script validates a clean tree, writes the **What's new** notes, bumps
the Cargo manifests and installer version example, runs the release checks, commits
`chore(release): prepare v<version>`, and creates the annotated tag; the
pushed tag triggers the `Release` workflow: four targets, a measured
performance report per target, `scripts/qualify_artifact.py` re-qualifying
each packed binary (surface smoke, release-mode unit suite, sandbox probes,
and the mock evals), checksums, a signed manifest, SBOM, and attestations.
Measuring and re-qualifying are separate jobs that run at the same time on
the binary the build job packed. Each can be restarted on its own, and
nothing is published until all of them pass.
Signing requires the `BONSAI_RELEASE_PUBLIC_KEY` variable and
`BONSAI_RELEASE_PRIVATE_KEY` secret; the workflow refuses to publish on a
mismatch. `scripts/release.sh --help` is the runbook. See
[Security model](security.md#release-integrity) for verification.

The website pins its Cargo command to the first published `vX.Y.Z` release
returned by GitHub. If the lookup is unavailable, the command builds the
default branch. Preparing a version bump leaves the website installable
while its release is pending.

`scripts/write-whats-new.py <version>` writes the notes. It gives the commits
since the last regular release to bonsai with your saved provider and stores up
to six highlights in `src/whats_new/releases.json`, which the build embeds. The
release script stops for you to edit them. You can also run it earlier and
commit the result, because existing notes are kept (`--force` replaces them).
Internal commit types such as `refactor` and `test` are left out. The workflow
refuses a tag without notes unless the release has only internal commits.

### Publishing APT on the docs site

The **Bonsai docs and APT** workflow publishes one Pages artifact. Jekyll
renders `docs/` and the archive builder adds `/apt/` afterwards. Keep the
existing `docs.bonsaicode.ai` domain and the install section on
`bonsaicode.ai`. No additional repository, site or DNS entry is needed.

1. Merge the workflows on `master`. Keep the current Pages source until
   the **Release** workflow has published a regular `vX.Y.Z` tag with
   `bonsai-cli` and `bonsai-desktop` for amd64 and arm64 plus signed
   `SHA256SUMS`. Explicit release candidates stay out of APT.
2. Run **Bonsai docs and APT** manually from `master`. While Pages still
   serves `/docs` from the branch, this builds and verifies the artifact
   without deploying it. Check the rendered homepage, `apt.html`,
   `apt/bonsai.sources` and `apt/dists/stable/InRelease` in the artifact.
3. In the existing repository, open **Settings → Pages → Build and
   deployment**. Set **Source** to **GitHub Actions** and run the same
   workflow again. Check the domain and HTTPS after deployment.
4. Follow [the public setup instructions](apt.md) in clean amd64 and arm64
   environments. Check `apt-cache policy`, install each package separately,
   then test both, a targeted upgrade and removal. The install page shows
   APT commands only when the public source file matches its pinned digest.

The workflow checks each DEB against the signed checksums using
`BONSAI_RELEASE_PUBLIC_KEY`. It keeps the two newest package versions.
Before deployment, APT verifies the signatures and reads both indexes
from the staged files. A missing package or invalid source stops the run.
The separate `BONSAI_APT_SIGNING_KEY` environment secret in `github-pages`
must match `packaging/bonsai-archive-keyring.asc`. Keep that environment
restricted to `master`. Only the signing step reads the armored private
key. For a key change, rotate the environment secret and public file,
update the fingerprint and both source checksums in `docs/apt.md` and
`site/index.html`, and have existing users reinstall the verified source
file. Losing the private key also requires this procedure.

The workflow runs after successful releases, on changes to the docs or
archive builder, and weekly. Watch for failures and disabled schedules.
The signed metadata expires after 30 days. Rerun the workflow to refresh
it. If verification fails, the previous deployment stays live. Fix bad
packages with a higher version so installed copies receive the fix. Monitor
archive size and bandwidth against [GitHub Pages limits](https://docs.github.com/en/pages/getting-started-with-github-pages/github-pages-limits).

To test the archive locally on Debian or Ubuntu, install `apt-utils`,
`dpkg-dev`, `gnupg`, `openssl` and `python3`. Run
`python3 -B scripts/test_apt_repo.py`. It uses disposable test keys
and isolated APT state.

## Documentation map

These docs live in `docs/` and are split by topic — start at the
[index](README.md). Keep `README.md` (quick tour) and `AGENTS.md` (agent
conventions) in their existing roles. GitHub milestones and issues track
unfinished work, while GitHub Releases contain release notes.
