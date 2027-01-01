# Experimental server preview

`bonsai serve` exposes one canonical workspace over HTTP + SSE. The API is
**unstable**, version `experimental-v0`, rooted at `/api/experimental/v0`.
This is a single-operator preview, not a multi-user service. See
[server-changelog.md](server-changelog.md) for contract changes.

## Install and start

Build with the stable Rust toolchain:

```sh
cargo build --release --locked
# Run in the workspace, not the source checkout unless that is your workspace.
/path/to/bonsai serve
```

The default listener is `127.0.0.1:0`. Startup reports the actual URL and a
**token file path and ID**, never the secret. `$BONSAI_HOME` (default
`~/.bonsai`) must be outside the workspace. Do not publish the token file or
put it in source control. Its mode is 0600; SQLite stores only its hash.

Use **Settings → Providers** or `/authorize` in Desktop or `bonsai web`
to connect a provider. The browser UI can open without credentials. Plain
`bonsai serve` requires an authorized provider. `BONSAI_PROVIDER` selects a
connection at startup and the usual provider environment variables apply.
HTTP provider setup requires the separate `providers` scope.

Bonsai loads project-owned hooks, MCP servers and configuration only after
local approval in Desktop or the TUI. API authentication grants no repository
trust. Server autonomy starts at Ask. A workspace-wide
`control` token may select a level up to the one the operator saved in bonsai
(`/mode` in the TUI), never above it. Browser agents have independent, durable
policies, defaulting to Ask in the New chat form. A session-scoped token can
read that session's policy and change it while loaded, without changing any
other agent. Lowering the operator ceiling clamps loaded policies; an explicit
policy lowered this way remains lowered after reload. The legacy `/autonomy`
endpoint changes only the default for sessions created without a policy and
the live policies of those inheriting it. It cannot change explicit choices.
Create and resume never start a model or restore a goal into execution.

A second server for the same canonical workspace fails fast. The OS owner lock
is separate from persisted session claims and is retained through runtime drain.
Stop with **Ctrl-C / SIGINT** and wait for successful exit. A failed or timed-out
drain is an error, not a successful shutdown. SIGKILL is crash recovery, not
clean shutdown; after restart explicitly resume and submit a new command.

Options:

| Option | Meaning |
| --- | --- |
| `--bind IP:PORT` | Literal IP only; defaults to `127.0.0.1:0` |
| `--allow-remote` | Explicit opt-in for a non-loopback bind |
| `--tls-cert PATH --tls-key PATH` | PEM certificate/key; both required together |
| `--allow-origin https://client.example` | Repeatable, exact origin, no trailing slash |
| `--allow-host api.example:443` | Repeatable exact Host authority |
| `--agents 3` | Sessions loaded at once, 1–8 (default 3); see Parallel agents |

Non-loopback requires **both** remote opt-in and TLS. Prefer loopback behind a
trusted tunnel or TLS reverse proxy. Forwarded headers are not identity; configure
the exact Host the proxy sends. No wildcard CORS, cookies, query credentials or
no-auth mode. Browser preflight is public only after Host/Origin validation;
the actual resource request always requires Bearer. Browser clients need fetch
streaming with Authorization, not credential-less EventSource.

## Built-in web UI

The server also serves its own browser client ([desktop.md](desktop.md)).
In a narrow chat, open **⋯** for **Find in chat**, **Command palette** and
**Settings**. Attach files to the left of the draft and send or stop on the
right. The agent, model and autonomy controls sit below the draft. For file
edits, **Allow once** and **Deny** sit side by side. Open **More options**
to see any session or project rules before deciding.
For a single workspace file, the heading shows the action, path and line
counts above the changed lines. Scroll a long path to see its end, or
scroll through a large diff while keeping the decision buttons in reach.

In chat, substeps stay under their parent step. Numbered lists can resume
after a paragraph or code block. Checkboxes in answers show task status
and cannot be toggled. Quotes and horizontal rules also render as the
answer arrives.

Phone replies use the browser’s base text size and follow Appearance.
Tap the context percentage to open the run tabs. Code blocks wrap by default.
Turn off **Wrap lines** to scroll sideways. **Copy code** preserves
the original indentation and line breaks.

These paths are outside `/api/experimental/v0` and grant no API access:

| Path | Purpose |
| --- | --- |
| `GET /`, `GET /ui/*`, `GET /s/<id>[/review\|/plan]`, `GET /plans[/<id>]`, `GET /settings` | Embedded static assets, no token; Host policy applies; strict CSP (`script-src 'self'`, no framing). Session, review, plan, library and settings deep links serve the page itself |
| `POST /ui/launch` | Trades the one-time code `bonsai web` put in the sign-in link's fragment for the startup token. Own-origin `Origin` required; single use; expires after 120 s; `Cache-Control: no-store`. With a valid bearer token instead of a body it answers `{code}`, which signs the same tab in after its next reload: single use, held in server memory only, valid for 7 days or until the server stops |

Cargo optimizes and precompresses the embedded assets without Node.js.
It minifies scripts and strips standalone top-level stylesheet comments,
preserving CSS license markers and the contents of rules. The
server negotiates gzip using `Accept-Encoding` quality values, with an identity
fallback and 406 when neither representation is acceptable. GET and HEAD share
the selected representation's headers and strong ETag; conditional requests can
return 304. `Vary: Accept-Encoding` keeps identity and gzip caches separate.
Only static UI responses use this path; API responses and event streams are
unchanged. The build rejects an embedded gzip total of 165,000 bytes or more.

The server's own origin is always an allowed Origin, so the page can call the
API with the Bearer token it holds in memory; other origins still need
`--allow-origin`.

**Settings → Project** shows the project folder, trust and agent limits.
Signing in to the browser does not grant trust. For a restricted project,
open a terminal in that folder on the computer running Bonsai and run
`bonsai trust`. Check the path before confirming, then retry the action in
the same browser chat. In [Desktop](desktop.md#workspace-trust), open
**Settings → Project → Manage workspace trust…** instead.
To change the agent limit, restart the server with `--agents`.
Notification event choices (approval, question, done, failed) and appearance are saved in browser storage. **New chats** stores
new-chat defaults for this browser origin and overrides by workspace path.
Changing a default leaves existing sessions and server policy unchanged.
The desktop app stores these preferences across server port changes.
Browser notifications require an explicit opt-in.
Session alerts fire only while the tab is hidden. **Send test alert** in
Settings checks delivery in the foreground without using session data.
The [desktop app](desktop.md#notifications-and-shortcuts)
manages native notifications separately for each workspace. There are no
credential fields.

Foreground text/image prompts and selected plan comments save the
same ten retained turn checkpoints as the TUI and headless surfaces. They
record the prior conversation, transcript boundary and observed file journal
in the session's actual execution worktree. Rewind is available in Review, run
context and the command palette. The picker requires an explicit checkpoint
selection and explains conversation, files and combined restoration. Browsing
checkpoints never loads an agent; an archived session offers an explicit Load
session action. Recovery uses the existing workspace/trust and conflicting-edit
guards. A [fork](#recovery) starts a separate session from a checkpoint.

## Parallel agents

One server runs up to `--agents` sessions at once (default 3). Two of its
agents never edit one checkout together (other Bonsai processes, such as a TUI
in the same folder, are not coordinated with and share the checkout):

- One loaded session at a time works in the checkout itself. When a session
  needs it and the one holding it is idle, that one is unloaded.
- When the holder is working, a session that has never run gets its own
  managed Git worktree instead: a recovery point that snapshots the checkout,
  uncommitted changes included (`bonsai recovery list` shows it). It needs a
  trusted Git workspace whose bonsai home is outside the repository; otherwise
  the session waits (409 `slot_busy`).
- A session that already ran in the checkout is never moved silently; it
  waits for the checkout (409 `slot_busy`), and the web UI shows it read-only
  meanwhile. Resuming it with `isolation: "worktree"` is the explicit move: it
  continues in a new worktree snapshotted from the checkout as it is then
  (uncommitted changes included), and its environment note maps the
  checkout's paths in its history to the worktree.
- A session keeps its worktree across reloads until it is landed with
  `POST /sessions/{id}/worktree` (or `bonsai recovery merge|keep|discard`).
  A merge applies the result to the checkout, three-way when the checkout has
  moved on, and refuses (applying nothing) on conflicts or while an agent
  works in the checkout. `GET /sessions/{id}/worktree` shows the change and
  how a merge would go without landing anything.
- Loading never cancels work: only idle sessions are unloaded to make room;
  with every slot working, a load answers 409 `agents_busy`.

## Operator tokens

Run token commands from the same workspace and with the same BONSAI_HOME:

```sh
bonsai serve token mint --output /private/operator/read-token --ttl 3600 --scope read --session 12
bonsai serve token revoke TOKEN_ID
```

The output must be a new file outside the workspace in an existing directory.
TTL is 1–86400 seconds (default 3600). Repeat `--scope` and `--session` to narrow
access; omitting scopes grants the four ordinary scopes; omitting sessions makes it workspace-wide.
The startup token of `bonsai serve`, `bonsai web` and the desktop app stays valid
while its server runs, including after sleep. Stopping the server with
Ctrl+C, Unix SIGTERM or closing the Windows console revokes it and removes its startup file.
After a crash it expires within an hour. On Unix,
the next start in that workspace after expiry removes the file if its identity
still matches. Older startup files lack this ownership record and stay in
place. Tokens created with `token mint --output` keep their own TTL. Their
files stay under operator control.
There is no HTTP mint endpoint. Revocation/expiry stops new commands and streams,
not already accepted execution or its children. Use a different valid control
token to interrupt. Tokens do not roll back completed effects.

| Scope | Operations |
| --- | --- |
| `read` | list/get/events, including sensitive prompts and tool/file content |
| `control` | create/resume/messages/interrupt; create requires workspace-wide scope |
| `respond` | respond to a particular currently pending interaction |
| `artifacts` | list/download registered artifacts |
| `providers` | operator-only provider setup; explicit grant, workspace-wide only |

Read is **not** public status access. Artifact isolation does not hide information
already present in transcripts. Redaction is best-effort, not a guarantee of
finding secrets in arbitrary user/tool content.

## Check compatibility before sending work

With a workspace read token, run
`python3 examples/server_client.py --url "$URL" --token-file "$TOKEN_FILE" about`.
Check the version and `protocol` in the reply from `GET /about`.

| Field | Values in this preview |
| --- | --- |
| `api_version` | `experimental-v0` |
| `protocol.schemas` | `requests@0` for JSON commands, `events@0` for SSE events, `snapshot@0` for the initial state |
| `protocol.capabilities` | `permission`, `interrupt`, `resume`, `diff`, `replay`, `request-id` |

Send `Bonsai-Require: events@0, snapshot@0, replay` on a stream if your
client needs all three. Every comma-separated name in every instance of
this header must match exactly. Names use ASCII letters, digits, hyphens
and `@`. An empty or malformed entry returns 400 `invalid_requirements`.
An unknown name returns 406 `unsupported_requirement` before dispatch,
so a rejected mutation leaves its request ID available. Omitting the
header keeps existing clients working. The checks grant no permissions.

A browser client on an origin listed with `--allow-origin` can read
`Bonsai-API-Version` on authenticated API responses, including the 400 and
406 replies above. Check `response.status` and `error.code` before retrying.
A failed fetch alone does not establish a version mismatch.

Older servers may ignore the header. If the required metadata is missing,
stop before issuing a command that depends on it. A session-scoped client
can obtain the supported list from its operator without acquiring a
workspace token. Preview schemas can still change before v1.

## Requests and errors

Every response, including errors/downloads, carries
`Bonsai-API-Version: experimental-v0`. Errors have
`{"error":{"code":"scope_denied","message":"scope_denied","request_id":"..."}}`.
Use code/status, not local diagnostic text. Unknown fields in command bodies
are rejected. Message input is user content only, never system prompts or raw tool
results, arbitrary paths or safety settings. Provider setup is a separate operator capability described below.

Except for provider setup, mutation bodies contain a caller-chosen `request_id` (1–128 ASCII letters,
digits, `-_.:`). Persist it before sending and reuse **only for identical retries**.
A duplicate returns the recorded result; different content under that ID conflicts.
An admitted request interrupted by crash is not replayed. An unfinished mutation
may require operator recovery/new ID; never blindly reissue effects with new IDs.
Dedupe is reauthorized, not a public result cache. Interaction responses are also
correlated to session/run/prompt and consumed once by the engine.

For `POST /sessions/{id}/plan/save`, 409 `plan_not_saved` confirms that the
library transaction rolled back. If the user chooses Save again, send a fresh
`request_id` for the displayed revision. The original ID remains reserved
and returns 409 `interrupted_acceptance`. A timeout or 500 can follow a
committed save. Check the library before taking further action.

| Method | Relative path | Body / behavior |
| --- | --- | --- |
| GET | `/sessions/{id}/checkpoints` | session `read`; up to ten newest `{id,prompt,transcript_position,code_state}` summaries plus `{session_id,revision,ready,reason}`. Never loads an agent or decodes context/file payloads. An unloaded session has `revision:null`, `ready:false`, `reason:"resume_required"`; a running foreground/child process, active goal lease or pending interaction gives `session_busy`; failed persistence gives `recovery_required`. `code_state` is `resume_required`, `pending_journal`, `different_worktree` or `check_on_restore`. The last is provisional: actual file postimages, saved trust and journal coverage are checked on restore |
| POST | `/sessions/{id}/fork` | workspace `control`. Send `{request_id,checkpoint_id,revision}` to create an isolated session before the selected message. Returns `{state:"forked",session_id,parent_id,checkpoint_id,prompt}`. |
| POST | `/sessions/{id}/rewind` | session `control`; `{request_id,checkpoint_id,revision,mode:"code"\|"conversation"\|"both"}` → `{session_id,checkpoint_id,mode,state:"rewound",prompt}`. Requires an idle loaded owner and the exact opaque revision from the listing. Refuses queued starts, active work/children/prompts, stale selections, missing checkpoints, and overlapping edits. Code restoration requires the operator's currently saved workspace trust. Successful duplicates return the original receipt even after unload; they never execute another restore |
| GET | `/about` | workspace-wide `read` only; `{version, api_version, protocol, workspace:{name,path,trust,session_count,last_activity_ms}, limits:{agents,loaded,daily_cost_micros,idle_policy}}`. Trust is `trusted` or `restricted`, read from the persisted workspace-trust namespace. `daily_cost_micros: null` means no global daily cap; `idle_policy: "on_demand"` means idle agents make room when a slot is needed. This is read-only and never loads an agent; it reports only the canonical workspace, not other projects in the database. Session-scoped tokens cannot read it |
| GET | `/whats-new` | workspace-wide `read`; `{releases:[{version,date,highlights:[{title,detail}]}]}` with the newest release notes in this build, or an empty list |
| POST | `/whats-new` | workspace-wide `control`; `{request_id}` → `{releases}` in the same shape. The first caller after an update gets every release since the last one shown, at most three. Later callers and new installs get an empty list. The terminal app shares the record |
| GET | `/plans?offset=0&limit=50` | workspace-wide `read`; canonical-workspace saved plan summaries, newest first; limit 1–100; `{plans:[{id,title,branch,source_session_id,status,execution_session_id,saved_at_ms,updated_at_ms,section_count,task_count}],next_offset}`. `status` is `draft` or `started`; `next_offset` is `null` at the end |
| GET | `/plans/{id}` | workspace-wide `read`; `{summary,plan}` containing the frozen saved document; foreign-workspace and missing IDs return 404 `not_found` |
| POST | `/plans/{id}/open` | workspace-wide `control`; `{request_id}` → 201 `{session_id,saved_plan_id,mode:"planning"}`. Creates a fresh, unloaded planning session with the saved document and no prior conversation; it does not reserve an agent slot or call a model. Start coding explicitly with the session's `/start` endpoint |
| DELETE | `/sessions` | Requires workspace-wide `read` and `control`. Send `{request_id, sessions: [id], project: false}` for one session. For several selected sessions send `project: false`, the exact IDs and `selected_count` equal to their count (greater than one). For the whole project send `project: true` with the full reviewed ID list and omit `selected_count`. Empty lists and mismatched counts are rejected. Deletion is atomic. Returns `{deleted: count}`. A changed list, live agent, pending start or unfinished worktree prevents deletion. Files, saved plans and project configuration stay. |
| POST | `/sessions` | `{request_id, provider_id?, model?, reasoning?, context_size?, autonomy?, work_mode?}` → 201 + session_id; `reasoning` is `default` or one of the model's `efforts` (else 400 `unknown_effort`); a model must be one `GET /models` offers (both fields or neither, else 400 `unknown_model`); omitted, the server's default. `context_size` is as for `/sessions/{id}/model`. Explicit `autonomy` is saved atomically with the unloaded session; canonical levels only, capped at the saved operator level. Omission retains legacy inheritance. `work_mode` is as for `/sessions/{id}/work-mode`; omitted, the chat starts in the mode saved in bonsai |
| POST | `/sessions/{id}/queue` | session `control`; `{request_id,text,images?,goal?,mode?,isolation?,max_autonomy}` → 202 + the queued entry. Requires a fresh session with no conversation, goal or admitted run. Freezes its model selection, first message, optional goal, `mode` (`coding` default or `planning`), `isolation` (`auto` default, `checkout` or `worktree`) and canonical approval limit; at most 100 pending entries per workspace. 409 `queue_conflict` for an existing start or used session; 429 `queue_full` |
| DELETE | `/sessions/{id}/queue` | session `control`; `{request_id,queue_id}` removes exactly the displayed pending entry, without starting it or deleting its session. 409 `queue_changed` if it already started or was replaced |
| POST | `/sessions/{id}/queue/release` | session `control`; `{request_id,queue_id,max_autonomy}` confirms a held start at the approval limit shown by the client and replaces its authorization reference with the current token. 409 `autonomy_changed` if the effective policy is now higher; 409 `queue_changed` for a stale entry |
| GET | `/sessions?after=0&limit=50` | workspace/scope-filtered list; limit 1–100; each entry has `id`, `title`, `updated_at_ms`, `cost_micros` (null when pricing is unknown), `live`, `working`, `run_started_at_ms`, `task_started_at_ms` and `task_ended_at_ms` (latest task attempt, null when unavailable), `goal_state`, `provider_id`, `model`, `reasoning`, `loaded` (this server has it loaded), `pending_interactions` (prompts waiting on it; 0 unless loaded), `pending_questions` (the question subset), `pending_requests` (see [Mission control metadata](#mission-control-metadata)), `completion_status` (latest persisted completion-report status, or `null`), `last_finished` (latest run to finish while loaded), `worktree` (`{id,state}` of its unlanded worktree, or `null`; with `combined: true` it is the combined result of agents that worked for the session, which itself works in the checkout, and `checks` (`{status,freshness,passed,total}` or `null`) says what its checks came to, including status `blocked` when a command was refused and no check failed) and `landed` (`{outcome,branch}` of its latest landed worktree, `outcome` being `merged`, `kept` or `discarded` and `branch` the kept branch, while it has no unlanded one; otherwise `null`); the response also carries `agents: {limit, loaded}` |
| GET | `/models` | `{default:{provider_id,model}, groups:[{provider_id,label,models,capabilities}]}`: every model of every currently authorized connection; refreshed after provider setup without restarting agents. Each model's `capabilities` entry has `{context,output,features,unverified,efforts,sizes}`; `efforts` lists the reasoning efforts it accepts, weakest first, and is empty when it has none. `sizes` is `{window,minimum,maximum,choices:[{tokens?,label,note,compact_at,chosen?,caution?}]}`: the context size in use and those on offer; a choice without `tokens` is automatic, and `maximum` is null when unknown |
| GET | `/providers` | Operator `providers` scope, workspace-wide only. `{current,persistence,providers:[{id,label,method,setup_method,origin,settings}]}`; methods: `ready`, `key`, `codex`, `endpoint`, `endpoint_key`. Origins omit paths, query strings and credentials. No secrets are returned |
| POST | `/providers/test` | Operator `providers` scope. Accepts only `{id}` for a connected provider. Performs read-only discovery with a 10-second timeout. Returns `{status}` with reachable, unauthorized, forbidden, quota, rate_limited, unsupported, timeout or unavailable. Never returns raw upstream diagnostics or sends a generation request. A public listing does not validate chat access. |
| POST | `/providers` | Same operator scope. `{id,key?,endpoint?,model?,replace?,origin?,context_window?,persistence?}` → `{connected:true}`; transactional TUI authorization; a blank endpoint model uses the same model discovery as the TUI. Key and endpoint requirements follow the listed method; `codex` imports the server machine’s CLI cache; `ready` selects an existing connection for new agents. With `replace:true`, use `setup_method` to update an existing connection instead. Sanitized `400 provider_setup_failed` includes a safe explanation. Secret bodies are never stored in admission/idempotency journals. Running agents retain their existing runtime; newly loaded agents use the updated connection state |
| GET, POST | `/agents` | Operator `providers` scope. `{trusted,tools,agents:[{name,description,origin,enabled,models:{model,effort,fallback_model,fallback_effort}}]}`; custom agents add `tools`, `instructions`, `place`, `editable` and `switchable`. Actions: `{action:"enable",name,on}`; `{action:"assign",name,models}` with models as `connection:model` (null means the chat's); `{action:"save",name,scope?,description,instructions,tools?,models?}`, where `scope` (`project` or `global`) creates a new one and its absence edits in place, keeping other fields and comments; `{action:"delete",name}` for custom agents. See [library routes](#library-routes) |
| GET, POST | `/skills` | Operator `providers` scope. `{trusted,skills:[{name,description,origin,enabled,active,hint,place}]}`. Actions: `{action:"enable",name,on}`; `{action:"review",content}` parses a `SKILL.md` and returns what it would add without writing; `{action:"add",scope,content}`; `{action:"delete",name}` removes the `SKILL.md` of a skill that is not built in |
| GET | `/skills/{name}` | Operator `providers` scope. `{name,description,body,truncated,place}` |
| GET, POST | `/mcp` | Operator `providers` scope. `{trusted,servers:[{name,origin,transport,target,secrets,enabled,switchable,allow_tools}],problems}`; `secrets` names environment variables and headers, never values. Actions: `{action:"enable",name,on}`; `{action:"check",name}` connects once and returns `{name,status:"connected",tools}` or `{name,status:"failed",message}`; `{action:"add",scope,name,server,confirmed?}` with `server` as `{transport:"http",url,token_env?}` or `{transport:"stdio",command,args,env}`. A `stdio` server starts a program, so it needs `confirmed:true` (else 409 `confirmation_required`). `{action:"delete",name}` takes the entry out of the settings file that defines it |
| GET | `/autonomy` | workspace-wide `read`; `{level, ceiling, levels}`: the legacy default and selectable levels (ask up to the operator's saved level) |
| POST | `/autonomy` | `{request_id,level}`; workspace-wide `control` token; 403 `above_operator_level` past the ceiling |
| GET | `/history/cleanup` | workspace-wide `read`; `{delete_after, choices}`: how long completed sessions are kept (`off`, `14 days`, `30 days` or `90 days`) |
| POST | `/history/cleanup` | `{request_id,delete_after}`; workspace-wide `control` token; 400 `unknown_cleanup`. Saves the operator's choice for every project; removal happens at the next start and then once a day. Archived or open sessions, unfinished goals, queued starts and unmerged worktrees always stay |
| GET | `/sessions/{id}/autonomy` | session `read`; `{session_id,level,ceiling,levels,inherited}`; effective policy without loading the runtime. Inherited sessions follow the legacy default |
| POST | `/sessions/{id}/autonomy` | session `control`; `{request_id,level}`; only a loaded session, including during a run. Saves this agent's explicit policy, independent of the legacy default and other agents. 400 `unknown_level` for noncanonical names, 403 `above_operator_level` past the ceiling |
| GET | `/sessions/{id}?offset=0&limit=100` | paginated transcript, state, mode, goal, pending, usage; loaded sessions also plan/todo/budget |
| GET | `/sessions/{id}/goal` | current goal and elapsed milliseconds, or `null` when none exists |
| POST | `/sessions/{id}/goal` | `{request_id,action,objective?}`; set, pause, resume, or clear the goal |
| POST | `/sessions/{id}/model` | `{request_id,provider_id,model,reasoning?,context_size?,reload?}` (`reload:true` also refreshes unchanged selections after credential replacement). Moves the session to a model `GET /models` offers, only while idle (409 `session_busy`). A loaded session changes in place: its event stream, history, tools and MCP servers stay, and `SessionStart` hooks do not run again. `reasoning` is `default` or one of the model's `efforts` (else 400 `unknown_effort`); omitted, the connection's saved effort applies to a new model. `context_size` holds the model to that many tokens in every session, `0` means automatic (400 `context_size_out_of_range`); omitted, the saved size stays. The answer is `{session_id,provider_id,model,reasoning,supports_images}`, where `supports_images` is `null` when nothing is loaded. `reload:true`, or a session that is not loaded, loads it on the model instead (409 `slot_busy` or `agents_busy` when it cannot load yet, the new model then applying on its next load). A failure keeps the old model (409 `model_switch_failed`) |
| GET | `/sessions/{id}/context` | session `read`; `{session_id,context}` for a loaded session, also during a run (409 `session_not_loaded` otherwise). `context` is `{used,limit,compact_at,compacted_at_ms,categories:[{id,label,about,tokens,items,smaller:{count,tokens}}],on_demand,hint:{text,items},details,sizes}`: estimated tokens the next request sends, by category, largest first. An item is `{id,kind,label,tokens,pinned,shortened,left_out,can_pin,can_shorten,can_leave_out,restorable}`; `smaller` sums the rows too small to list, `on_demand` names tools sent only when needed, `details` holds technical lines, and `sizes` is as in `GET /models`. Items name content, never carry it |
| POST | `/sessions/{id}/context` | session `control`; `{request_id,action,items?,on?}`, only while idle (409 `session_busy`). `pin`, `shorten` (tool output only) and `leave_out` take up to 200 `items` and the wanted state `on`, so a repeat never flips it back; `restore` takes `items` and puts the messages behind a summary back; 409 `context_item_changed` when none of the rows accepts the change. `leave_out` lasts for the next model request; the others stay. `compact` takes neither and answers at once with `compacting:true`: the session is `compacting` until a `notice` reports the result, and `/interrupt` stops it. Returns `{session_id,compacting,changed,context}`; `changed` lists the rows this edit changed, so the opposite edit undoes exactly that |
| POST | `/sessions/{id}/resume` | `{request_id, isolation?}`; claims/loads only, in the checkout or a worktree (see Parallel agents); `isolation: "worktree"` puts a session that is not loaded and has no worktree into a new one, even when the checkout is free (and instead of waiting when it is busy); `isolation: "checkout"` never isolates a fresh session, so it waits (`slot_busy`) while another agent works in the checkout; without `isolation` the placement is automatic; 409 `slot_busy` while it must wait for the checkout, `agents_busy` while every slot works, `worktree_unavailable` when a worktree was asked for and cannot be made |
| GET | `/sessions/{id}/worktree` | preview of landing, read-only (safe while the agent works): `{session_id, merge: {status, conflicts}, files, omitted}`; `files` are per-file diffs of the worktree (live, or its saved result) against its baseline, in the tool-diff format with secrets redacted; `omitted` lists `{path,added,removed,kind}` shown without content (binary, over 512 KiB, or past 200 files); `merge.status` is `clean` (the checkout still holds the baseline), `three_way`, `applied` (the checkout already holds the result), `conflicts` with the conflicting paths, or `open` with the files that still hold markers from conflicts settled earlier, as a dry run against the checkout as it is now; 404 `no_worktree`, 409 `worktree_failed` |
| GET | `/sessions/{id}/worktree/conflicts` | workspace-wide `read`; every conflict between the worktree and the checkout as both are now, read-only: `{session_id,revision,agent,conflicts:[{path,kind,…}]}`, as in [the fixture](server-contract.json). `agent` is false for a combined result, where no agent can be asked to settle the rest. `kind: "lines"` has `parts`: agreed stretches `{same:{start,left_out,end}}` cut to the lines next to a conflict, and conflicts `{project,base,agent,masked}`. `kind: "versions"` has the files each side holds, `project` and `agent`: `[{path,bytes,text,masked}]`, empty where that side deleted it, `text: null` when binary or over 512 KiB. Secrets are redacted, and `masked` says where; 404 `no_worktree`, 409 `worktree_failed` |
| POST | `/sessions/{id}/worktree/conflicts` | workspace-wide `control`; `{request_id,revision,choices}` → `{session_id,open,request}`. `choices` maps a conflict's `path` to one choice per conflict in it, in order: `"project"`, `"agent"`, `"both"`, `{"text":"…"}` or `"open"`. A `versions` conflict takes `"project"`, `"agent"` or `"open"`. Brings the checkout's current files into the worktree of an idle session with those choices made, unloading it first; the checkout is not changed, and landing afterwards is a clean merge or commit. Conflicts without a choice stay `open`: their lines are left between markers, `request` is a message that asks the agent to settle them, and a merge or commit is refused until the markers are gone. 400 `invalid_choices` with the reason; 409 `changes_moved` when either side differs from `revision`, `session_busy`, `no_worktree` or `worktree_failed` |
| GET | `/sessions/search?q=…` | `read`; chats of this project whose user or assistant messages hold `q`, most recently updated first, at most 50: `{matches:[{session_id,position,role,hits,before,match,after}]}`. Words match in order, ignoring case and punctuation, and the last one may be incomplete. `hits` counts the matching messages; the rest describes the newest one: `position` is its index in the session's transcript and `before`+`match`+`after` is the line around the text. Credentials are masked; when the text itself is part of one, `match` is `null`. A token limited to sessions searches only those. 400 `invalid_search` for an empty `q` or one over 256 bytes |
| POST | `/sessions/{id}/checks` | Session `control` on an idle loaded coding session without an active goal, in a trusted workspace. `{request_id,kind?}` with `kind` `test` or `build` returns 202 `{run_id,state}`; without `kind` it runs the tests, or the build when the project has no tests. Runs each command from `[verification]` in `.bonsai/config.toml`, or the detected ones, once and in order, with the session's normal approvals and sandbox and at most 15 minutes each. No model call and no edits: a failure is recorded in the completion report's `verification` and the next command still runs. The commands and their output stay in the conversation. 403 `workspace_untrusted`; 409 `checks_unavailable` without a command, `checks_need_coding_agent` for the plan agent, `session_busy` while anything runs |
| GET | `/sessions/{id}/finish` | workspace-wide `read`; what a commit of this session's work would hold, read-only (safe while the agent works): `{session_id,source,revision,branch,files:[{path,added,removed,kind,owned}],message,suggested_branch,alternatives?,blocked,builds_on,check_summary?,replay_differs?}`. The optional `check_summary` is display text about recorded checks on the full workspace at preview time. It does not cover a selected subset or a future commit. No command runs. Combined worktrees use their own check results. When `replay_differs` is true, the proposed commit may differ from the worktree. Show worktree results separately and label the commit unverified, even when there is no parent check summary. `source` is `checkout`, or `worktree` when the session has unlanded worktree work: then `files` is that whole change, `builds_on` lists the files among them that already held uncommitted edits when the agent started (those edits stay out), and `blocked` also explains a change that depends on them or no longer applies to the branch. Paths are relative to the repository root and limited to the workspace. `owned` marks files this session changed; the rest are other uncommitted edits. `message` and the unused `suggested_branch` describe the default selection. They use the title or short request from the editing turns when those agree, otherwise a file summary, without a model call. For a changed checkout selection, optional `alternatives.files` lists a `{message,suggested_branch}` pair per file in preview order. Use the common pair for the selected files or `alternatives.mixed` when their subjects differ. Keep user edits to each field. `branch` is `null` on a detached `HEAD`; `blocked` explains an unfinished merge, rebase, cherry-pick, revert or conflict, otherwise `null`. An optional `last_commit` object gives the saved `branch`, its `commit` and the current local `tip` of that branch, even if another branch is checked out. A missing or unreadable branch has a null tip. Offer a destination preview only when the tip matches the saved commit. Reading this field does not contact the forge. Needs saved workspace trust (403 `workspace_untrusted`); 409 `finish_unavailable` with the reason outside Git |
| POST | `/sessions/{id}/finish` | workspace-wide `control`; `{request_id,revision,files,message,branch?}` → `{session_id,commit,branch,files}`. bonsai runs `git commit` on exactly `files` as they are on disk, under the user's own identity, hooks and signing; other staged and unstaged work stays as it was. `branch` creates a new branch at `HEAD`; omitted, the commit goes to the checked-out branch. Nothing is pushed. A refused commit restores the branch and index. With `source: worktree`, `files` must name every file: the change becomes one commit on top of the checked-out branch's tip and the worktree is removed; a new branch leaves the checkout alone, the current branch is fast-forwarded and refuses to overwrite uncommitted files. The response waits for commit hooks (up to 10 minutes), and a retry with the same `request_id` returns the receipt. 400 `invalid_finish` with the reason; 409 `changes_moved` when the checkout differs from `revision`, `finish_failed` with Git's or a hook's output, `slot_busy` while an agent works in a checkout the commit involves or another commit runs, `session_busy` while the worktree's own agent works; 403 `workspace_untrusted` |
| GET | `/sessions/{id}/publish` | workspace-wide `read` plus saved workspace trust; where the branch this session last committed to would be pushed, and the pull request that would open: `{session_id,revision,branch,commit,remote,url,repository,base,commits,commit_count,pull_request,title,body,blocked}`. Asks GitHub through the operator's `gh`, and sends and changes nothing. `url` never holds credentials; a fork's pull request goes to its parent. `body` is drafted from the commits, the issue of a `bonsai work issue` session (`Closes #30`) and the results of the checks that ran on the final files; show it before asking. `pull_request` is the open one a push would update. 400 `invalid_finish` with the reason, such as nothing committed yet or no remote; 409 `changes_moved` if the saved branch no longer points at the session commit. 409 `publish_unavailable` with what Git or `gh` said |
| POST | `/sessions/{id}/publish` | workspace-wide `control` plus saved workspace trust; `{request_id,revision,branch,title,body?}` → `{session_id,branch,commit,url,created,linked}`. The only request that sends anything to a remote: send it only on the user's explicit yes to the previewed destination. Pushes that commit without force and opens a draft pull request, or updates the open one (`created:false`). If `linked` is false the remote write succeeded but the session could not save the URL. Keep the receipt and do not push again to recreate the link. 409 `changes_moved` when the branch or destination is no longer the one in `revision`, and nothing was sent; 409 `publish_failed` says whether the branch was already pushed. A default branch is never pushed. A retry with the same `request_id` returns the receipt |
| GET | `/sessions/{id}/pull-request` | workspace-wide `read` plus saved workspace trust; `{session_id,pull_request}`, `null` until one was opened, else `{number,url,title,state,draft,checks:{passed,failed,pending,cancelled,failures}}` read from GitHub now, where `failures` names the failed checks and a cancelled check is not a failure. Counts are zero until the full GitHub head matches the session commit and checks appear. A different saved branch or PR during lookup returns 409 `changes_moved`. A failed lookup returns 409 `pull_request_unavailable` |
| GET | `/mentions?q=src` | File suggestions for an unsent first message in the current project. Same workspace grants, trust and limits as session suggestions. Creates no session. |
| GET | `/sessions/{id}/mentions?q=src` | File suggestions for chat. Requires workspace-wide `read` and `control` plus saved workspace trust. Returns `{files,partial}` as shown in [the fixture](server-contract.json). See [file suggestions](#file-suggestions) |
| POST | `/sessions/{id}/review/questions` | Session `control` on an idle loaded session without an active goal. `{request_id,questions:[{location,code,text,source?}]}` returns 202 `{run_id,state}`. Each location labels a historical excerpt. The server frames locations and code as untrusted data and restricts this reply to built-in inspection tools. Empty batches and blank locations or questions return 400 `invalid_review_question`. Busy sessions and conflicting retries return 409 `message_conflict`. |
| POST | `/sessions/{id}/review/fixes` | Session `control` on an idle loaded coding session without an active goal. `{request_id,comments:[{intent,path,range,code,text,source?}]}` returns 202 `{run_id,state}`. Include at least one `fix`. Only exact workspace paths with `fix` permit edits for this reply and its retries. An `ask` adds context without granting access to edit. Normal approvals apply. No shell or delegation. Use an empty range for file comments. Malformed batches return 400, conflicts return 409. |
| GET | `/sessions/{id}/export` | the whole transcript as a download (`content-disposition: attachment; filename="bonsai-session-{id}.md"`), read scope; `?format=markdown` (default: a `##` heading per turn, tool calls as list items with results cut to 40 lines and diffs to 80, the completion report with its check commands) or `?format=json` (`{session_id,title,provider_id,model,updated_at_ms,usage,transcript}` with every entry in the session-read shape; sample under `export` in `server-contract.json`); both formats are redacted and render through the same code as `bonsai export`; a loaded session exports its live transcript; 400 `invalid_format` |
| POST | `/sessions/{id}/worktree` | `{request_id,action}` with `merge`, `keep` or `discard`; lands an idle session's worktree (`{message}`), unloading it first; 409 `session_busy`, `no_worktree`, `slot_busy` (a merge waits while an agent works in the checkout) or `worktree_failed` with Git's reason (a conflicting merge applies nothing; settle it with `/worktree/conflicts`) |
| POST | `/sessions/{id}/messages` | `{request_id,text,images?,max_autonomy?,queued_after?,into_run?,retry?:{after_run_id}}` → 202 + run_id, acceptance not completion. An optional canonical `max_autonomy` binds a queued first message to the user's chosen approval limit; 409 `autonomy_changed` if the live policy is higher. It never grants authority. `queued_after` requires the named run to still be the latest and idle. An outdated reply receives 409 and cannot become a goal follow-up. `into_run` adds the message to exactly that running turn. The agent reads it at its next model call, after running tools finish, in the order received, and it never answers a pending request. 409 when that run ended, was cancelled or takes no messages (review replies, plan comments and check runs), and it never starts a run. The receipt carries the same `run_id`; delivery follows as for goal follow-ups, and a retry returns `interrupted` when the run ended without reading it. Without `into_run` a busy session without an active goal still answers 409. `retry` admits only a new run after the displayed failure or interruption, never a follow-up (see Recovery below). Image input and limits are described below |
| GET | `/sessions/{id}/outputs/{name}` | session `read`; `{path,text,truncated}`: everything a command printed when its result has `truncation`. `name` is the file name in `truncation.path`. Text is sanitized, redacted and limited to about 4 MiB from the start. 404 `not_found` unless this transcript names the file, `output_gone` once it is deleted |
| GET | `/sessions/{id}/images/{image_id}` | `read` scope and owning-session authorization; a bounded PNG thumbnail, or the original static image with `?original=true`; 404 for absent images. Always authenticated, no-store and nosniff; credentials stay in headers |
| POST | `/sessions/{id}/mode` | `{request_id,mode}` with `coding` or `planning` (the read-only plan agent, which writes only the plan document); switches a loaded, idle session and keeps its conversation (`{session_id,mode}`); every session's snapshot carries its persisted `mode` (a reload restores it; `start` sets it back to `coding`); 409 `resume_required`, `session_busy` |
| POST | `/sessions/{id}/ask` | session `control`; `{question}` answers a question about a loaded chat without adding the question or the answer to it → `{session_id,answer}`. It also works during a run, runs no tool and can take up to 180 seconds. Its tokens count toward the session. Nothing is stored, so a retry asks again. 400 `invalid_question` (empty or over 4000 characters); 409 `question_busy` (one at a time), `question_not_ready`, `question_stopped`, `budget_exhausted`, `session_not_loaded`; 502 `no_answer`, `provider_error`; 504 `answer_timeout` |
| POST | `/sessions/{id}/title` | session `control`; `{request_id,title}` renames the chat → `{session_id,title}`. Spaces are tidied to one line. Loaded or not, also while it works. The agent no longer changes a title set this way. 400 `invalid_title` when it is empty, longer than 80 characters or holds control characters |
| POST | `/sessions/{id}/work-mode` | session `control`; `{request_id,work_mode}` with `full`, `smol`, `tiny` or `pure`: how much prompt and how many tools go out with each request ([work modes](context.md#work-modes)) → `{session_id,work_mode}`. Applies to this chat only and stays with it; the mode saved in bonsai does not change. Loaded or not, but only while idle (409 `session_busy`). 400 `unknown_work_mode`. Each `/sessions` entry carries its `work_mode` |
| POST | `/sessions/{id}/plan/tasks` | `{request_id,revision,phase?,index,done}` or `{request_id,revision,phase?,index,status}`: updates one plan task by position (`phase` omitted for flat tasks), only at the displayed `revision` → `{session_id,revision,done,status}`. `status` is `todo`, `in_progress` or `done`; supply exactly one of `done` and `status` (400 `invalid_task_status` otherwise). An unchanged status retains the revision. An idle session saves at once, a running one with its run; the `plan` event follows. 409 `resume_required`, `plan_changed`; 400 `invalid_task` |
| POST | `/sessions/{id}/plan/comments` | session `control`; `{request_id,comment:{intent,text,selection:{revision,target,start,end,quote}}}` → 202 `{run_id,state,mode:"planning"}`. `intent` is `revise` or `finding`. Validates the exact current range, switches the idle session to the read-only planner, and sends the author's instruction with the selected context in an untrusted frame. `finding` asks the planner to record a finding through its existing tools. Retries reuse the same run even after the plan changes. 409 `resume_required`, `session_busy`, `plan_changed`, `comment_conflict`; 400 `invalid_plan_comment` or `invalid_plan_selection` |
| POST | `/sessions/{id}/plan/save` | workspace-wide `control`; `{request_id,revision}` freezes exactly the displayed revision → `{saved_plan:summary,revision}`. Re-saving a linked session updates the same library entry; later canvas edits do not change the snapshot. 409 `resume_required`, `plan_changed` or `plan_not_saved`. 400 `empty_plan` when the title or content is empty. Saving never starts execution; explicit `/start` marks the linked library entry `started` |
| POST | `/sessions/{id}/plan/split` | session `control`; `{request_id,goal}`: `/batch <goal>` — switches the idle session to the read-only planner, which drafts the goal as tasks that several agents can do at once → 202 `{run_id,state,mode:"planning"}`. Starts none of them. 409 `resume_required`, `session_busy`, `start_conflict`; 400 `invalid_goal` |
| POST | `/sessions/{id}/start` | `{request_id,phase?,parallel?}`: the TUI's `/start` — hands the session's plan (or the zero-based `phase` of a phased plan) to the coding agent in a fresh context seeded with the plan and its todos, and runs it under the operator's run budget → 202 `{run_id,state,mode:"coding"}`; the run's user message is "Implement plan: {title}"; retries with the same `request_id` return the same run; `parallel: true` instead gives every open task an agent and a worktree of its own and combines what they write, without a model call for the session itself; the result is then the session's `worktree`. 409 `resume_required`, `session_busy`, `no_plan`, `plan_not_parallel` with the reason; 400 `invalid_phase`, also for `phase` with `parallel` |
| POST | `/sessions/{id}/interrupt` | `{request_id,run_id?}` returns `cancellation_requested` |
| GET | `/sessions/{id}/events` | SSE; requires loaded session |
| POST | `/sessions/{id}/interactions/{prompt_id}/responses` | `{request_id,run_id,answer}` |
| GET | `/sessions/{id}/artifacts` | explicitly registered artifacts |
| GET | `/sessions/{id}/artifacts/{artifact_id}` | attachment, octet-stream, nosniff |

Both review endpoints accept an optional `source` on every entry in a batch.
Supply all entries with `{id,path,anchor,line,end?,removed?,replyTo?}` or omit
the field throughout. The comment ID and optional parent ID are UUIDs.
The anchor identifies a recorded edit and the first line of the selection.
Line numbers are one-based and inclusive. Use a null line for file comments.
The path, old/new side and range must match the submitted location.
Source fields are for display only and never enter the agent prompt or
determine file permissions.

With these references, the live `user_message` and saved transcript entry
include a `review` array. Each entry contains the source fields, `intent`,
`text`, `code`, `state` (sent), `runId`, `batch`, `readOnly` and `scoped`.
Local decisions and notes stay in the client. A plain user message has no
review metadata, even if its text resembles a review request.

When a queued goal starts, the first `user_message` and the saved transcript
show `/goal` followed by the submitted objective, as in the terminal.
Later goal changes leave the original message intact. The agent receives
the objective through its
active goal and the same short instruction to start.

The session-list response includes `queue`, restricted to the sessions on that
page. Entries contain `{id,queue_id,text,text_truncated,goal,mode,isolation,autonomy,queued_at_ms,
state,reason,run_id}`; `id` is the session ID and `autonomy` the maximum agreed
level. `text` is a preview of up to 1024 characters; `text_truncated` indicates
omitted text. The complete request is persisted and delivered to the controller.
Pending states are `queued`, `starting`, or `held`; completed and removed
entries disappear from this list. Authorization references are never exposed.
The server starts entries in FIFO order independently of connected clients,
using the same pool, controller, ownership checks and permission path. A held
head waits for confirmation or removal before later entries can start.

Before each start the server rechecks the original token's expiry, revocation,
workspace and session scope, the saved operator ceiling and the agent's policy.
Changed authorization, increased autonomy, altered session state or failed
placement holds the entry with a reason. Ordinary session mutations return 409
`start_queued` while the first message is pending; remove it before editing the
session. A server restart holds queued/in-progress admission for explicit
confirmation (`server_restarted`), never automatic execution. Already admitted
first messages are deduplicated durably and never replayed after a crash.

Session-list entries keep their saved `model` and add nullable `model_choice`:
the exact offered model id that selector resolves to, or `null` when unavailable.
Resolution uses the engine's catalog within the same connection and never adds
an option to the authorized list. Clients use `model_choice` for the picker,
palette and new work derived from that session; unavailable selections stay
visible using their saved id. Reading these fields never loads a runtime or
rewrites history. `GET /models` resolves its default selection the same way.

Plan task snapshots retain the existing `{text,done}` shape for ordinary
checklists. Rich tasks may also carry `id`, `folder`, `files`, `depends_on`, and
`status:"in_progress"`; completed/todo state is always represented by `done`.
IDs are unique within a plan (1–64 ASCII letters, digits, hyphens or
underscores); dependencies refer to those IDs and must form a DAG. Renaming
and reordering retain IDs; deleting a task or phase removes incoming edges.
`folder` names a repository already opened and separately trusted by the user.
It requires a task ID and a nonempty file list. Parallel tasks take their write
scope from `files` within that repository. Neither field grants access to a new root. The
planner can write string labels or structured tasks in `plan_replace_draft`,
inspect IDs with `plan_tasks` `operation:"inspect"`, and change metadata with
`operation:"configure"`. Board and Graph are projections of this same stored
document. Existing plans and saved library entries need no manual conversion.

Plan selections address Markdown source after CRLF/CR normalization to LF;
`start` and exclusive `end` count UTF-16 code units (at Unicode boundaries),
and `quote` must equal that exact substring. A selection is nonblank and at
most 4,096 code units; the author's `text` is nonblank and at most 16,384 UTF-8
bytes. `target` is one of `{kind:"title"}`, `{kind:"section_heading",index}`,
`{kind:"section_body",index}`, `{kind:"phase_name",phase}`,
`{kind:"task",phase:null|index,index}`, or `{kind:"question",index}`; all
positions are zero-based. Comments never queue against a changing document.
Their compact author-facing transcript keeps the comment and selected text;
the model receives the structured revision/range metadata as context.
Completion requires a successful plan mutation tool (`plan_mutation` effect,
`plan_mutated` evidence), rather than a workspace file edit. Merely replying
or reading the plan leaves a `plan_mutation_missing` completion gap.

Images are optional message parts: `images: [{name,mime_type,data_base64}]`.
Use static PNG, JPEG or WebP, up to four images, 5 MiB each and 10 MiB combined
per message. Decoded images must fit 8,000 pixels per side and 16 megapixels;
animated PNG/WebP and other formats are refused. Names are nonempty, at most
128 characters, without control characters. The server validates actual bytes,
format and dimensions on at most two blocking workers before taking the shared
mutation fence. POST requests to `/sessions/{id}/messages` and
`/sessions/{id}/queue` have a 15 MiB encoded-body allowance. Other bodies
retain 1 MiB, and message text remains capped at 1 MiB.

A queued first turn accepts the same images. Goals still require text.
Queue admission stores validated images in the session and includes their
references in the retry identity. The queue response omits image data.
Removing an unstarted request also removes its pending images.

`GET /models` includes `supports_images` in each offered model’s capabilities,
using that same runtime decision even when catalog metadata is absent. New
chat checks it before creating a session, retaining the text and attachments
when a text-only model is selected. Older clients may ignore the added field.
The server still checks every queued image at admission.

Loaded session snapshots (GET and SSE) include `sandbox`, display text for
the current [command and web tool limits](sandbox.md#network-policy) in
**Run details → Activity**. Unloaded history omits it. Clients must use
the normal permission flow regardless of this label.

Loaded snapshots expose `supports_images`, using the same catalog attachment
feature or provider vision capability as the TUI. A nonvision model returns
409 `image_model_unsupported`; invalid uploads return 400 `invalid_images`,
without admitting a run or storing a blob. Text may be empty when an image is
present. Images enter the shared engine as user content parts; they grant no
workspace access. Goal follow-ups support images too, with 20 MiB of image
data allowed in the current undelivered queue (409 `image_queue_full`).

Image bytes and a thumbnail are stored with their session, atomically with
the acceptance receipt. Receipts compare text and ordered image references,
including names; changing attachments requires a new request ID. The
`user_image_message` transcript shape is `{text,images:[{id,name,mime_type,
byte_len,width,height}]}`; follow-up rows carry the same optional `images`.
IDs are content hashes scoped by session, never paths. Snapshots, events and
JSON exports carry these small references, not base64. Markdown and terminal
views retain attachment names and dimensions. Image-only receipt recovery
never resends uncertain input. The UI keeps unsent drafts in memory per
session, loads authenticated thumbnails only near the visible conversation,
and fetches the original only when the user opens it.

Only one session may execute, including children/background tasks/terminals.
During an active goal run, messages can be queued as follow-ups to that same
run. Any other running turn takes them when the request names it in `into_run`.
The limit is 64 per run. Other busy chat requests conflict. A queued message is
accepted before it is delivered: the `message_delivery` event
reports `delivered` when the agent receives it or `interrupted` if the run
ends first. Retrying the same request ID returns its recorded state; after a
crash, unresolved accepted requests are marked interrupted on resume. Switching
sessions may release an idle runtime, never silently cancel an active runtime.
Status, interrupt and interaction responses remain responsive during execution.

Send the displayed `run_id` with an interrupt to avoid stopping a later run.
An idle session or a different active run returns 409 `interrupt_conflict`.
An explicit null, empty or malformed target returns 400. Omitting `run_id`
keeps the legacy behavior of interrupting the loaded session. Replaying a
successful request returns its receipt even after the run ends. Reusing the
request ID with a different target returns 409 `request_conflict`.
The UI shows **Stopping…** until a lifecycle event or snapshot confirms
the run has ended. The resume endpoint does not accept `run_id`.

New follow-ups emit `followup_message` as soon as admission is recorded. Their
durable transcript entries use `type: followup_message` with the same run and
request identity, text and state. Updates replace that row, so equal text from
different requests stays distinct. Live snapshots include `queued_followups`,
the current run's queued request IDs, under the same watermark as the transcript;
this keeps the queue count correct even when its rows are outside the history
page. JSON and Markdown exports retain delivery evidence.

An undelivered follow-up remains visible after a normal stop with state
`interrupted`. If a crash leaves no proof of receipt, state is `unknown` and the
UI says "Delivery unknown (run interrupted)". Neither state becomes model input
on resume, and neither automatically resends. Only delivered follow-ups belong
to replayed conversation history. Retrying an uncertain HTTP response uses its
original request ID; a newly acknowledged Send uses a new one.

### File suggestions

Pass a single URL-encoded `q` value of up to 256 UTF-8 bytes. An empty
query lists short paths first. Other queries fuzzy-match filenames and
directories in the selected session’s checkout, including its managed
worktree. Searching a parked session leaves it unloaded. Before session
creation, `/mentions` searches the trusted project root.

The response contains up to 12 relative file paths. Suggestions exclude
hidden entries, symlinks, ignored files and image types that the text
mention handler skips. SVG source is eligible. File contents are only
resolved through the normal agent mention flow on send.
The server caches one checkout index for five seconds, walks at most
50,000 entries to depth 64 and retains up to 8 MiB of paths. `partial`
indicates extra matches, a walk error or an entry or byte limit.

A malformed query returns 400 `invalid_search`. Missing permissions or
workspace trust return 403 `scope_denied` or `workspace_untrusted`.
A missing or redirected checkout returns 409 `checkout_unavailable`.

### Recovery

Fork and rewind answer with `prompt`: the full text of the selected message, so
a client can offer it for editing. It is `null` for a message with images and
for a `code` rewind. Receipts do not store it: a repeated rewind request omits
it, and a repeated fork request has it until the fork runs its own turn.

A conversation fork requires an idle loaded parent and the current checkpoint
revision. It copies the earlier transcript, its image references and bytes,
and the saved model context with stable message IDs. It shares the provider
cache-routing key. Providers decide whether a prefix is a cache hit.
The child starts unloaded in coding mode with Ask approval, fresh usage and
no inherited goals, read evidence or pending actions. No prompt runs.
Session listings include `forked_from` when the parent is visible to the caller.

The child has its own managed Git worktree based on the current checkout.
The checkpoint selects history only. Unmerged changes in other worktrees
stay separate. Saved workspace trust is required and `worktree_unavailable`
refuses the fork if isolation fails. The child, worktree link and receipt
commit together. Retry a lost response with the identical request ID and
body, including after unloading the parent.

Checkpoint rewind is an explicit idle operation. `conversation` drops the
selected prompt and later conversation while preserving files; `code` restores
the observed file changes and keeps conversation history; `both` does both.
Usage, verification history, goals, plans and todos are not rolled back. Code
recovery leaves the Git index and unrelated edits alone and refuses unavailable
journals, unsafe paths or conflicting postimages. It cannot promise recovery of
arbitrary external effects. Read evidence is invalidated before further work.

A successful rewind replaces the live transcript, clears obsolete event replay,
and tells connected SSE clients to resnapshot. Old event cursors cannot replay
removed messages. Return to the checkpoint listing after `checkpoint_changed`,
`checkpoint_not_found`, `session_busy`, `workspace_untrusted` or
`rewind_conflict`; a new reviewed selection uses a new request ID. Never create
a new ID automatically after a lost response: retry the identical request to
read its durable receipt. `recovery_required` means a failed commit may have
changed files; the loaded runtime blocks execution and automatic unloading.
Stop the server and reconcile the files and saved state through local recovery
before resuming; restarting alone does not reconcile a failed file/state commit.

The browser keeps an uncertain restore request in tab memory even if its
dialog is closed or another session is opened. Check rewind result resends
the exact selection and request ID; it never creates another restore. New
work in that session waits for the result, while its editable draft and
attachments remain intact. A known refusal of the initial restore offers
Refresh checkpoints and requires another reviewed selection. Local recovery
errors remain blocked.

The console's Retry sends a continuation as a new message with
`retry: {after_run_id: <the snapshot's run_id>}`. Resume an archived session
first and use `null` when the newly loaded snapshot has no run id. Admission
requires the same run id, an idle worker and a failed or interrupted latest completion without
an outstanding controller/persistence failure. Otherwise it returns 409 `message_conflict`; recovery never
queues into an active goal. A duplicate `request_id` returns its original
receipt before checking this fence, including after the retry completed.

This asks the agent to continue the existing conversation and completed work.
The new run is held to the request it continues, not to the wording of the
retry: a stopped explanation may finish as text, while a request for changes
still fails when nothing was done. Instructions added to `text` can only add
requirements.
It does not automatically roll back files or replay recorded tool calls. The
browser keeps unsent drafts, reuses the same
request id after an uncertain HTTP response, and offers the action only on the
latest failed or interrupted turn. Stopped, blocked and budget-exhausted completions
do not become automatic retries.
Controller/persistence failures still require local recovery before execution;
their failed lifecycle state does not expose a Retry action.

Execution errors use `execution_failed` and the fixed message
`Execution failed; inspect local diagnostics` in live events, transcript pages
and downloads. Older servers saved this exact message as a command error.
It still projects as a run failure. Other saved terminal command errors
appear as a `command_output` status saying `A terminal command could not run.`
They preserve page offsets and do not offer Retry. Private diagnostics stay
local. Normal tool output retains its existing bounded contract.

The goal endpoint is a point-in-time read of the persisted record and requires
the session's `read` scope. It works for unloaded sessions. Loaded-session
snapshots include the goal, and the event stream publishes ordered `goal`
events containing the current record or `null` after removal. `elapsed_ms` (and
`goal_elapsed_ms` in session snapshots) combines recorded run time with the
verified live run, excluding paused and unobserved crash gaps. Poll the endpoint
for timer updates; goal events are emitted on state changes, not on each tick.
Goal controls require `control` scope
and a loaded session. `set` requires an objective; `pause`, `resume`, and
`clear` do not accept one. Setting or replacing an objective never starts a
model run. Replacing a goal or pausing an active goal requests cancellation
of the current run; resume is available after that run settles. Clients must
submit a separate message to start work and cannot set completion or usage.

Ordinary coding goals can use the existing foreground delegation tool. A goal
does not approve a parallel plan or change tool access. Independent writer
results still awaiting review keep the goal open, including after reload.

A pending prompt exposes its kind and allowed decisions. Permission/web/extension/
hook prompts use `{"kind":"permission","decision":"allow_once"}` or `deny`;
other permission decisions are allowed only as advertised. Sandbox prompts use
`{"kind":"sandbox","decision":"allow_once"}` or `deny`. Use `allow_for_session`
only when advertised. It is omitted for a combined destructive confirmation.
Questions use `{"kind":"question","choices":[0]}`; null cancels. A question with
an empty `options` list asks for text: answer `{"kind":"question","text":"main"}`,
at most 512 bytes. There is no HTTP approve-all beyond the
commands listed in one prompt. Unknown, stale, wrong-run or wrong-type
answers cannot grant authority.

For an agent question advertising `allow_custom: true`, the user can also
send `text` instead of picking an option. To add a note, send
`{"kind":"question","choices":[0],"note":"Keep the tests."}`.
Each alternative or note must be a nonblank line of at most 512 UTF-8
bytes without control characters. A note requires valid choices. Never
combine `text` with `choices` or `note`. The answer applies only to that
question. It grants no permissions.

In the browser, use the **Other…** field and send your answer. For a
single choice with a note, type the note first and click the choice.
For several choices, tick the options, type the note and choose **Answer**.

For a permission, sandbox, web domain or extension tool prompt, a client can
also reply with `{"kind":"deny_and_explain","text":"Show me the patch first."}`.
This refuses just that action and sends the reason with the failed tool result
in the current turn. It grants no permission and saves no rule. Send one
nonblank line of at most 512 UTF-8 bytes, without control characters or a
`decision` field. Questions and hook trust prompts reject this answer.

Several workers can have pending prompts at once. For a permission request
in an `interaction` event or the snapshot’s `pending` list, show `origin`
when present as plain text alongside the full `command`, including any diff.
The origin labels the sender and can be null. It neither identifies the
prompt nor limits a saved permission to that worker.

In the [preview fixtures](server-contract.json), the worker asks to create
`report.txt`. To deny that request in session 12, send `requests.answer` to
`POST /sessions/12/interactions/8/responses`. The numeric prompt `request_id`
(`8`) goes in the URL. The body carries the active `run_id` (`run-1`)
and a client-chosen idempotency key (`request_id` of `request-3`).
Do not echo `origin` in the answer. When `interaction_resolved` arrives,
remove only the prompt with the matching numeric `request_id`.

Deferred question answers appear as ordinary history when the engine consumes
its local answer queue. The receipt includes the original question and chosen
labels, distinguishes a timed recommendation from user input, and is saved and
exported with the transcript. “Answer received” confirms the local answer, not
that a later provider request consumed it.

A permission prompt can include `scope`. For `command_family`, display the
`family` description alongside the command and offer `allow_similar` only
when advertised. It covers the named variations in this directory and
session. `allow_matching` retains exact-command semantics, as do the
project choices.

On eligible prompts, `recommended_decision` names the suggested button.
The client must still submit a user decision. Never promote `allow_once`.
A sandbox prompt offering `allow_similar` includes the permitted variations
in `family` and their additional access in `similar_access`. The value
`network` means process network access with filesystem confinement.
`outside` means a full escape for the displayed Docker inspection variants.
Both apply only in the same working directory and conversation. The
`allow_once` and `allow_for_session` actions for a sandbox prompt still
approve an exact full escape. A combined prompt never offers `allow_similar`.

For `files`, saved answers cover the
displayed targets and effects. `file_read` shows a credential file to the
model, and saved answers cover that file. For `https_read`, `allow_matching` covers the
displayed resource within this session and no project option is available.
For `once`, only `allow_once` and `deny` are valid. A `group` prompt lists
`count` commands that come next. `allow_once` allows exactly these, once each.
`ask_separately` sends a prompt for each command instead, and `deny` refuses
all of them. Show the whole list. Clients must use the
advertised `decisions` for each request. The controller rejects broader answers.

## Curl and Python example

Use a private header file, not the secret in process arguments:

```sh
BASE=http://127.0.0.1:PORT/api/experimental/v0
TOKEN_FILE=/private/path/reported-at-startup
umask 077
AUTH=$(mktemp)
printf 'Authorization: Bearer %s\n' "$(cat "$TOKEN_FILE")" > "$AUTH"
curl -H @"$AUTH" -H 'Content-Type: application/json' -d '{"request_id":"create-1"}' "$BASE/sessions"
curl -H @"$AUTH" -H 'Content-Type: application/json' -d '{"request_id":"resume-1"}' "$BASE/sessions/12/resume"
curl -N -H @"$AUTH" "$BASE/sessions/12/events"
# In another terminal, using the same private header file:
curl -H @"$AUTH" -H 'Content-Type: application/json' -d '{"request_id":"chat-1","text":"Inspect README.md"}' "$BASE/sessions/12/messages"
curl -H @"$AUTH" -H 'Content-Type: application/json' -d '{"request_id":"answer-1","run_id":"RUN","answer":{"kind":"permission","decision":"deny"}}' "$BASE/sessions/12/interactions/1/responses"
rm "$AUTH"
```

[examples/server_client.py](../examples/server_client.py) requires Python 3.10+
and only the standard library. It refuses redirects and ambient proxies, never
auto-approves prompts and verifies the API version:

```sh
python3 examples/server_client.py --url "$BASE" --token-file "$TOKEN_FILE" list
python3 examples/server_client.py --url "$BASE" --token-file "$TOKEN_FILE" --request-id create-2 create
python3 examples/server_client.py --url "$BASE" --token-file "$TOKEN_FILE" goal 12 set "Inspect README.md"
python3 examples/server_client.py --url "$BASE" --token-file "$TOKEN_FILE" goal 12 get
python3 examples/server_client.py --url "$BASE" --token-file "$TOKEN_FILE" message 12 "Inspect README.md"
python3 examples/server_client.py --url "$BASE" --token-file "$TOKEN_FILE" events 12
python3 examples/server_client.py --url "$BASE" --token-file "$TOKEN_FILE" answer 12 RUN 1 '{"kind":"permission","decision":"deny"}'
python3 examples/server_client.py --url "$BASE" --token-file "$TOKEN_FILE" interrupt 12 --run-id RUN
```

The example prints each event after its closing blank line. If the stream
ends mid-frame, it drops the partial frame and exits nonzero. To reconnect,
use `events 12 --last-event-id "$CURSOR"` with the last complete event ID.
After a [reset](#event-stream), discard the old cursor.

For a mutation you may need to retry, save a unique ID before the first
attempt and pass it with `--request-id` before the command. Repeat the
same command with that ID if the response is lost. Omitting the option
generates a fresh ID on every invocation. An explicitly empty ID is
rejected before sending.

If the connection drops, you press Ctrl-C while waiting, or the server
returns a 5xx error, the mutation may already have taken effect. The
example reports the uncertain outcome on standard error and includes
the generated `--request-id` if you omitted it. Check the current state
before retrying. The client never retries automatically.

Replace `RUN` with the displayed `run_id`. On HTTP failure the example exits
nonzero and prints the status and, when available, the protocol error code
to standard error. Three stop failures can return 409.

| Code | What to do |
| --- | --- |
| `interrupt_conflict` | Refresh the session to check which run is active. |
| `interrupted_acceptance` | Check the current state before sending another stop. The original request has no recorded outcome. |
| `request_conflict` | Check which command used this request ID. Reuse an ID only for the identical request. |

Keep `--run-id` when retrying. Omitting it could cancel a newer run.

Use `goal 12 pause`, `goal 12 resume`, or `goal 12 clear` for the other
controls. Mutations return an acknowledgement; use `goal 12 get` for the
current record. Setting or resuming a goal does not start a run: send a
message separately.

## Library routes

`/agents`, `/skills` and `/mcp` read and write the same files and settings as
the terminal commands of the same names. They are operator-only because an
entry takes part in every later chat. Each `POST` answers with the refreshed
list, and changes apply to chats loaded afterwards.

- A restricted project's own agents, skills and servers are neither listed nor
  added (409 `project_not_trusted`). Global entries stay available.
- Request bodies are never journaled. Secrets are referenced by environment
  variable name (`env`, `token_env`) and never sent, stored or returned.
- A new MCP server is appended to `config.toml`; comments and other entries stay
  as they are. A file that cannot be extended that way is refused with 409
  `config_not_editable`.
- An existing name is 409 `library_name_taken`; an unusable entry is 400
  `invalid_agent`, `invalid_skill` or `invalid_server`.

## Event stream

`GET /sessions/{id}/events` streams Server-Sent Events. Read complete SSE
frames even when a transport chunk contains several frames or only part
of one. The SSE event name determines how to read the JSON data.

- `snapshot` replaces local state and supplies a new cursor.
- `reset` with `reason: cursor_unavailable` has no ID. Discard the old
  cursor and read the snapshot that follows on the same connection.
  See the `restart` fixture in [server-contract.json](server-contract.json).
- `reset` with `resync_required: true` ends the stream. Reconnect without
  a cursor. A heartbeat never changes the cursor.

For an SSE frame named `event`, the JSON object's `kind` selects the
payload. The published set is fixed in
[server-contract.json](server-contract.json) under `event_kinds`, and a normal
`cargo test` run fails when the server projects a kind that is not published or
when this table lists one it no longer emits, so code, fixtures and this table
cannot drift apart.

| `kind` | payload | behavior |
| --- | --- | --- |
| `reset` | `{resync_required: true}` | The cursor cannot continue the stream: reconnect without one and replace local state from the fresh snapshot. |
| `user_message` | `{text,images?,run_id?,request_id?,delivery?,review?}` | User content received by the agent. Optional images are session-owned references. Follow-ups include their identity and `delivery: delivered`; update their existing row instead of appending a copy. |
| `followup_message` | `{message:{run_id,request_id,text,images?,state}}` | Accepted follow-up display evidence. Upsert by the run and request IDs, never by text. State is `queued`, `delivered`, `interrupted`, or `unknown`. |
| `message_delivery` | `{run_id, request_id, state}` | A queued follow-up was `delivered`, or `interrupted` because its run ended first. |
| `assistant_delta` | `{text}` | Incremental assistant text. |
| `assistant_done` | `{}` | The current assistant message ended. |
| `assistant_draft` | `{text}` | More of the answer while the model is still writing it. Provisional: the engine may hold an answer back, and only `assistant_delta` text is saved. Show it as unfinished or ignore it. The next `assistant_delta` carries the final text from its start and replaces the whole draft; `attempt_discarded` and the end of the run drop it. A snapshot taken mid-answer has the draft so far in `draft`. |
| `assistant_draft_withdrawn` | `{}` | The draft will not be delivered: remove it, without a notice. Reasoning stays. |
| `reasoning_delta` | `{text}` | Incremental reasoning text, when the provider streams it. |
| `attempt_started` | `{}` | A provider attempt began; a retry starts another one. |
| `attempt_discarded` | `{}` | Assistant/reasoning text from the current attempt was discarded and must be dropped; retain earlier conversation, tools and follow-ups. A client may show a quiet Retried notice when visible text was withdrawn. |
| `tool_started` | `{id, name, arguments, timing}` | A tool call began; `arguments` stays a raw JSON string. `timing.started_at_ms` matches the recorded invocation, including after reconnect. Older servers may omit timing. |
| `tool_output` | `{id, text}` | Current output preview from a running call. Replace the previous preview; `text` is not a delta. Large output uses a rolling head/tail window with a truncation notice. |
| `tool_result` | `{id, result, timing}` | Terminal result carrying the typed envelope, including file diffs, and the recorder's tool chronology. |
| `inspection` | `{inspection}` | Updated read-only reference, matched by its opaque `id`, never by a reusable tool-call or task id. Output sections are fetched separately. |
| `usage` | `{prompt_tokens, completion_tokens, cost_micros, context_tokens, context_limit}` | Cumulative session usage; `cost_micros` is null when pricing is unknown. `context_tokens` of `context_limit` is how full the context window is now; both are 0 before the first report. |
| `plan` | `{plan}` | Plan-canvas document replacement. |
| `todos` | `{todos}` | Todo list replacement. |
| `goal` | `{goal}` | Current goal record, or null after removal. |
| `completion` | `{report}` | Terminal completion report, published only after its writes land. |
| `status` | `{text}` | Replaceable live progress; never authoritative state or saved transcript history. |
| `notice` | `{text}` | Durable result or warning, shown as a transcript note and retained across reload/export. |
| `error` | `{code, message}` | Fixed, sanitized class of execution failure. |
| `interaction` | `{request}` | A prompt awaiting an answer; the shapes are above. |
| `interaction_resolved` | `{request_id}` | That prompt was answered, cancelled, or invalidated. |
| `lifecycle` | `{run_id, state}` | Run lifecycle transition; `run_id` is null when no run owns it. |

### Tool results and diffs

`tool_result.timing` matches the recorded `tool_activity.timing`: optional
`started_at_ms`, `finished_at_ms` and `legacy_duration_ms`. This lifecycle
includes approval waits. The last field uses a monotonic clock, while wall
timestamps can move backwards. Older servers may omit `timing`.

For foreground commands, `tool_result.result.execution` and the saved
`tool_result.execution` can carry `{started_at_ms, duration_ms}`. Both are
non-negative integers. Use `duration_ms` for command time, including a measured
zero. It covers local spawn through output collection, including failed exits
and timeouts. Omit the time when execution is absent, as with a denial before
launch, a cached or shared replay, or an older record.

Within one execution group, merge overlapping command intervals and total
their lengths to exclude idle gaps. The start coordinate uses a monotonic
clock anchored to wall time once per process. It is only for comparing
intervals in that group. Use the invocation timestamps for wall chronology.

Tool rows retain their position from the start callback; results update that
same row, even when parallel calls finish out of order or follow-ups arrive.
After execution and its children drain, unfinished calls become `interrupted`
before the terminal snapshot is saved. Partial typed output and inspection
references remain attached. Loading older completed runs also reconciles
unfinished rows, while leaving unknown historical timing and live tails intact.

`tool_result.result` is the surface-neutral envelope: `status` (`succeeded`,
`failed`, `started`, `skipped`, `interrupted`), `preview` (the short display
string), and `content`, a tagged object whose `type` picks the shape: `content`
(parts), `command` (rendered command, stdout, stderr, exit code, timeout,
truncation), `edit` (summary plus diff), `context` (provenance plus content),
`background_task`, `subagent`, `wait`. `background_task_id` and `subagent_id`
appear only when set.

New background-task and detached-subagent results can include `inspection`:
`{id, kind, task_id, state}`. `kind` is `background_task` or `subagent`; state is
`pending`, `running`, `succeeded`, `failed`, `timed_out`, `stopped` or `cancelled`.
The inspection id is opaque and session-owned. A task id such as `sub-1` is
process-local and is **not** a child session id or a URL.

`GET /sessions/{id}/inspections/{inspection_id}` requires `read` scope for that
session and workspace, and returns `{inspection, live}`. The full inspection adds
`sections: [{label, text, truncated}]`: sanitized, redacted plain-text evidence.
Output/activity/result sections retain at most 16 KiB each; command, working
directory, agent, model and prompt sections retain at most 4 KiB each. Truncation
keeps the tail. Child activity is a bounded recent log, not a full child session.
Inspection does not execute work or grant control or artifact access.

While the owning runtime exists, the server captures active records about every
250 ms and at turn completion. `live: false` means only the last recorded evidence
is available; an archived `running` state is not a claim that the work still runs.
Records survive normal session persistence/reload, and runtime namespaces prevent
reused task ids from redirecting old cards. Older transcripts have no inspection;
evicted process-local records can have no retained details. Unknown references
return 404. Snapshot pages and SSE omit section bytes; JSON export includes the
retained evidence.

A file mutation arrives as `content.type == "edit"` with a `diff` of `{path,
status, hunks, truncated, old_size, new_size, added_lines, removed_lines,
additional_files}`. `status` is `created`, `modified` or `deleted`; a hunk is
`{old_start, new_start, lines}` and a line is `{kind, content, old_line,
new_line}` with `kind` one of `context`, `added`, `removed`. `additional_files`
carries further files written by the same atomic call, so a multi-file edit
stays structured — render those too instead of showing only `path`. The pinned
example is the `tool_result` entry in
[server-contract.json](server-contract.json).

The line counts on a diff always describe that one edit. For a repeated path
the server also projects `net: {added, removed}` from the first recorded edit
through this one, including earlier transcript pages. Use the latest count for
each file in session summaries. Keep the individual diffs for inspection.
A `null` net means the available history cannot establish a total. A missing
field means a first edit or an older server. Session totals describe recorded
edits only. Finish independently compares the current checkout with Git.

A foreground shell command that changed project files has the same diff in
`changes`, next to its `command` content and also when it failed. `changes` is
absent when nothing changed or nothing can be shown. It leaves out binary files,
files over 256 KiB, credential files such as `.env`, and whatever is past 100
files or 512 KiB of diff text for one command. The completion report still
names every changed file. Commands that ran in parallel or in the background
have no `changes`.

### Mission control metadata

Each session list entry includes `pending_requests`, an array of
`{run_id, request_id, kind}` references. The kind is `question` or
`approval`. The list omits prompt text and answer choices. Use the
session, run and request IDs together to match the current snapshot
before focusing a prompt. Ignore references without an active run.
Unloaded sessions and sessions without pending prompts return `[]`.

The `last_finished` field is either `null` or `{run_id, status}`. It identifies
the latest turn that ended in the loaded controller, even if a newer turn
has started. The status comes from the completion report, or is `failed`
if execution or persistence failed before the controller could finish
normally. Rewind and unload clear this field. Loading a saved transcript
does not recreate it.

For alerts, take the first list as a baseline. Compare the session and run
IDs on later reads, using the same IDs to deduplicate live events. Only the
latest finish per session is available between polls. Older servers may
omit the field. The independent `completion_status` field still describes
the latest saved report and can outlive the controller. A session list row
with `unsaved_result: true` has a newer attempt that failed to save its result.
Show the unsaved result separately. Open the chat for the warning and skip
recovery actions for the older report.

Each `GET /models` group maps model IDs to available catalog facts in
`capabilities`. Entries have `context` and `output` token limits (nullable),
`features` and `unverified`. Missing entries have unknown capabilities.

Session-list entries also include `goal_objective` (up to 512 characters, or
null), `todos: {total, completed, in_progress, cancelled}`, `activity` (up to
160 characters of sanitized live progress including the current task when
available), `quiet_ms` (elapsed time since the last live event, otherwise null),
`changed_files` and `caveats` (counts from the latest completion), and
`completion_verification: {status, freshness, passed, total}`. Verification is
derived only from the latest persisted completion report; a later report with
no checks clears earlier verification. Missing or older freshness evidence is
not proof that delivered changes are verified. No check commands, output, paths
or workspace bindings are included in this projection.

The list reads saved counts and evidence in one batched query. Loaded agents
overlay their current todo counts and usage without acquiring the executing
engine's mutex. These are session todos, including cancelled work; cancelled items do
not increase the completed count. Full objectives and evidence remain in the
session view. Scoped lists never include metadata for sessions outside their
read authorization or workspace.

## Conformance before v1

Run the same sequence on a disposable project for each client. Record the
client build, server version, schema list and result of each step. Use a
mock endpoint and grant only the requested write once. Open the diff and
compare its added line with the saved file. Interrupt a slow answer, then
reconnect, resume and confirm no duplicate write or automatic approval.
Repeat with a server restart and an old event cursor to test recovery.

| Preview check | Approval and diff | Interrupt and recover |
| --- | --- | --- |
| Built-in web UI, Bonsai 0.10.0 development build, Chrome 159 | Approved once and compared the added line at phone width | Stopped, reloaded and resumed in the browser |
| `server_preview` integration test, same build | Rust driver and Python example share a session. The driver checks approval and the saved diff | Interrupted, restarted, resumed and verified no replay |

A repeat on macOS with the v0.11.0 tag and Chrome 159 checked
`requests@0`, `events@0` and `snapshot@0`. After the server restarted,
the harness supplied the old cursor on the first browser stream. The
browser received a reset and a fresh snapshot, then asked about a second
write. Denying it left the first file unchanged and the second absent.

These are first-party checks. The integration driver and example together
count as one workflow. The v1 freeze still needs a result from an independent
external client. ACP uses a different wire protocol.

## SSE, persistence and bounds

First connection sends a consistent snapshot with watermark, then ordered newer
events. The snapshot's `transcript` is the newest entries that fit 1 MiB and 100
entries; `offset` is where they start in the full transcript (`total` entries).
Loaded snapshots also carry `attempt_start`: the absolute transcript entry where
the current provider attempt began, or null outside an attempt. Capture it with
the watermark, before expanding grouped tools into display rows. It lets clients
withdraw only that attempt's assistant/reasoning text after a reconnect. Paging
older history must not change which text belongs to the attempt. Older servers
may omit the field; never assume missing metadata makes all saved text disposable.
The optional `status` field restores the current sanitized progress line for a
running session; it is null when idle and never becomes a transcript entry.
Durable notices use the `notice` event and `command_output` transcript entries.
If `unsaved_result` is true on a restored page, its final status entry warns
that a later attempt failed before saving its result. This entry counts toward
page offsets and is omitted from exports. Hide Retry and Resume for the older
report. Remove the notice when a new run starts. Older servers omit this field.
Older recorded internal retry/review/verification progress is excluded on load;
intentional notices, tool output, errors and completion reports remain available.
Page older entries with `GET /sessions/{id}?offset=&limit=`, or the newest with
`?tail=true&limit=`, so long sessions never exceed the SSE payload bound. Keep Last-Event-ID opaque: it includes process epoch, sink/load generation
and sequence. Reconnect with that header. Valid cursors replay within a bounded
in-memory window; gaps, replacement sink or restart cause explicit reset + snapshot.
Heartbeat/reset do not advance the event cursor. A resync-required reset ends a
lagging stream: reconnect without a cursor to obtain current state. A disconnected
client never cancels work or approves pending prompts. Deltas are not a durable log.
Persisted snapshots/reports are authoritative; completion is published after writes.

Body 1 MiB; pages ≤100; SSE clients 8; replay ≤1000 events/8 MiB;
download ≤64 MiB; requests 30 s; shutdown 30 s; concurrent requests 32;
request rate 100/s (process-wide fixed window); blocked SSE handoff 5 s.
Oversize/overload yields 413/429 or explicit resync, not an unbounded queue.
Existing cumulative session/child budgets still apply. A single event over the
SSE payload bound ends the stream with `reset` `{reason: "event_too_large",
resync_required: true}`; never treat reset as complete history.

Artifacts are immutable private copies with opaque ID, hash and size. Only trusted
backend qualification can publish; no filesystem browsing or model/HTTP arbitrary
path registration. Workspace tool outputs are **not** automatically downloadable.
The server publishes an allowlisted completion summary as a JSON attachment:
status, aggregate authorization/usage, verification status and review status only.
It excludes commands, reviewer text, paths and arbitrary diagnostics; `artifacts`
does not grant `read`. Arbitrary generated deliverables require an explicit trusted adapter. Symlink, hardlink,
replacement, size and in-copy metadata changes are rejected; download rechecks hash.

## Qualification and limitations

`cargo test --locked --test server_preview` launches a real binary with isolated
HOME/DB/workspace and mock provider, runs permissions/tools/diff, a Python request,
interrupt and restart/reconnect. Inline server tests cover token matrix, every prompt
type, artifact attacks, replay gaps, slow consumers and persistence failures.
`cargo test --locked --test surface_smoke` retains headless/TUI safety regressions.
[server-contract.json](server-contract.json) fixtures are checked against actual Rust
request DTOs, decision decoding and event projections by normal `cargo test`, and
the event-kind table above is checked against the enum both ways; CI therefore
rejects fixture and documentation drift. Breaking preview changes must be
recorded in [server-changelog.md](server-changelog.md) with client migration
guidance.

No uploads, general-purpose steering outside active goal runs, ACP,
parallel workspaces/scheduler or stable v1 compatibility. Pending prompts
and work are never automatically replayed on restart. After a hard crash, resume
can return 409 until the conservative 15-second heartbeat fence expires; retry
explicitly with a new request ID after a rejected/incomplete admission (an identical
ID retrieves historical acceptance, not a new attempt). A live OS owner is never displaced, regardless of heartbeat age. #46 is not a claim of
production multi-tenant security; ACP (#78) and the open-source web-client
evaluation (#79) remain separate work.


Provider setup uses the operator-only `providers` token scope because credentials
apply to the operator’s other projects too. Tokens issued when the desktop app or
`bonsai web` starts include it. Ordinary tokens retain the four existing default
scopes; explicit `bonsai serve token mint --scope providers ...` is required to
grant credential management. Session-scoped tokens cannot receive this scope.
Credentials follow the existing File/Keyring/Session preference; Session secrets
remain in server memory only. API-key setup configures credentials without a
provider network request; an accepted key is not a claim that the vendor verified it.


Each provider's `settings` is the common authorization form schema, derived from
connection metadata, catalog service origins, and saved session options. It
contains `{method,action,instruction,fields}`; each field supplies
`{id,label,kind,required,value,options,min,max}`. Kinds are `password`, `url`,
`text`, `number`, or `select`; options are `{id,label}`. Secret defaults are
always empty. Full endpoint paths are preserved only when the URL has no
userinfo, query, or fragment. The desktop startup window and Settings use the
same field renderer; the TUI shares service-origin, storage-default, and context
validation helpers. Credential storage choices come from `CredentialPersistence::ALL`.

`origin` is a catalog service-origin ID, including an opaque ID for the saved
configured endpoint; arbitrary origin IDs are refused. `context_window` is a
positive integer up to `u32::MAX`, or null for automatic context sizing.
`persistence` accepts the same `file`, `keyring`, and `session` choices as the TUI
and overrides the default for that connection's submitted credential.

Endpoint forms accept bare hosts through the common endpoint normalizer. Model
ID is optional: leaving it blank queries the configured endpoint's model list,
using its supplied key, and chooses the same default as the TUI. Entering a model
ID skips discovery. Authorization never sends project context.
