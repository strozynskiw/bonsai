# Skills

Skills are reusable instruction sets loaded **on demand** — the prompt
carries only a one-line index per skill; the body enters context only when
relevant. Skills are the one kind of external content bonsai injects as
*trusted* instructions, which is why project skills sit behind
[workspace trust](security.md#workspace-trust).

## Format

Each skill is a directory containing a `SKILL.md` with YAML frontmatter:

```markdown
---
name: deploy
description: Build, verify, and publish this project
activation:
  markers: [Cargo.toml]
  extensions: [rs]
---
Follow the repository release runbook. Stop before an external write unless it is
authorized by the current permission policy.
```

| Field | Required | Notes |
| --- | --- | --- |
| `name` | yes | use the directory name, on one line, without surrounding whitespace or `#` |
| `description` | yes | nonblank routing hint shown in the index and `/skills` |
| `activation` | no | any root marker or matching extension in the bounded project scan activates the skill. Omit for unconditional activation |
| `allowed-tools`, `model`, `effort` | recognized | **rejected** — a skill declaring them is skipped rather than silently un-enforced |

The instruction body must contain text and is capped at 16 KiB. Unknown
frontmatter keys are ignored for compatibility. Required strings reject
YAML nulls (`null`, `~` or an empty value). Quote `"null"` to use the word
literally. For a disk-based skill the loaded instructions identify the
directory containing `SKILL.md` as the base for relative links and scripts.
Loading a skill grants no extra filesystem or execution permissions.

## Discovery and precedence

Standard [resource directories](configuration.md#resource-directories),
highest first: `.bonsai/skills/` > `.claude/skills/` > `.agents/skills/` >
`$BONSAI_HOME/skills/`, with built-ins below all of them. A
higher-precedence skill of the same name shadows the lower one. Project
skills activate only after the workspace is trusted and bonsai restarts.

## Built-in skills

Two skills ship in the binary and are active by default.

- **`customize`** covers agents, themes, hooks, MCP, memory, skills and settings.
- **`provider-setup`** covers connections, models, local endpoints and credentials.

Bonsai's own checkout adds four contributor workflows under `.agents/skills/`.
Use `add-bonsai-provider` for catalog integrations, `refresh-models` to audit
bundled data, `verifier-tui` for isolated terminal checks and `verifier-web`
for the server, browser and desktop fixtures. These require project trust.

## How the model uses skills

The cacheable prompt prefix carries a **Skills index** (one line per active
skill, capped at 50). When a task matches, the model calls the `skill` tool
with the exact name; the body returns as trusted context. Loading is
deliberate — the index tells the model what exists; the body costs context
only when fetched.

## Commands

- **`/skills`** — the skill manager: every definition with kind, provenance
  (project/global/built-in), activation hint, loaded state, and
  shadowed/disabled status. Space turns a skill off **for good**; Enter
  loads/unloads a body for the session.
- **`/skills disable|enable <name>`** — the same persistent toggle from the
  command line.
- **`/skill <name>`** — load one skill's instructions into context
  explicitly.

## Turning a skill off for good

Space in `/skills`, or `/skills disable <name>`, writes the name to that
skill's `.disabled` list — the list the next launch reads, so a disabled
skill is never advertised and never loadable again until it is re-enabled:

```
.bonsai/skills/.disabled   # project skills and built-ins, for this repository
$BONSAI_HOME/skills/.disabled   # global skills, for every project
```

- One name per line; blank lines and `#` comments are ignored, and other
  lines survive the rewrite. A name listed in either scope is disabled.
- The scope follows the skill: a global skill's toggle writes the global
  list (off everywhere), while a project skill — and every built-in, whose
  `SKILL.md` is compiled in — writes the project list.
- Enabling also checks trusted project lists under `.claude/skills` and
  `.agents/skills`. A project toggle preserves a same-named global opt-out.
- A disabled user skill stays listed in `/skills` as `disabled` so Space can
  turn it back on; a disabled built-in keeps its row too.
- The toggle applies live as well: the `skill` tool stops offering it and
  the prompt's Skills index re-renders without a relaunch.

Edits to skill files are picked up by a registry reload — mid-session
enable/disable is live.

## Where this lives in the code

| Concern | Location |
| --- | --- |
| Registry, precedence, rendering | `src/resource/skill.rs` |
| Frontmatter parsing | `src/resource/frontmatter.rs` |
| Activation rules | `src/resource/activation.rs` |
| Built-ins | `src/resource/builtin.rs`, `skills/builtin/` |
| The `skill` tool | `src/tool/skill.rs` |
