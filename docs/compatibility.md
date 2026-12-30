# Compatibility and upgrades

Bonsai is currently pre-1.0. Desktop and the CLI install independently
and share one database. Before downgrading, read [upgrade and rollback](#automatic-upgrade-backup-and-rollback).
The following compatibility commitments apply to 1.x. Fixtures under
`tests/fixtures/upgrade/v0.1.0-alpha.1/` also cover the original public alpha.

## 1.x compatibility surface

| Surface | 1.0 schema | 1.x promise |
| --- | --- | --- |
| Global/project `.bonsai/config.toml` | `schema_version = 1` | Existing v1 keys keep their meaning and type. New optional keys may be added. A breaking change requires a new schema version and migration guidance. |
| SQLite session/database state | ordered SQLx migrations | Every newer 1.x binary upgrades older 1.x state automatically. Applied migrations are immutable. User sessions and resumable state survive the upgrade. |
| Custom provider connection/model TOML | implicit format 1 | Existing connection, transport, auth, discovery, target, reasoning, and pricing fields remain accepted through 1.x. Additions are optional. |
| Skills and custom agents | implicit frontmatter format 1 | Existing documented frontmatter fields and Markdown bodies remain accepted. Unknown frontmatter keys remain ignorable; unsupported security capabilities still fail closed. |
| Hooks and MCP server config | config schema 1 | Existing documented fields and defaults retain their meaning. New capabilities or action/transport kinds are additive and opt-in. |
| MCP tool identity | `mcp__<server>__<tool>` | The wire-name mapping and dotted permission identity `mcp.<server>.<tool>` remain stable. A remote server changing its own tool name/schema is external to this promise and may trigger a new approval. |
| Headless `--report brief` | `schema_version: 1` | One object per run. Existing fields, types, and `status` values (`succeeded`, `failed`, `blocked`, `budget_exhausted`) are retained; consumers must tolerate new optional fields. Exit code `4` keeps meaning "blocked on a caller decision". |
| Headless `json` and `stream-json` | `schema_version: 1` | Every JSON object/event carries the version. Existing fields, types, status values, and event meanings are retained; consumers must tolerate new optional fields, enum values, and event types. Breaking output changes require schema 2. |

The CLI's human-readable text and TUI layout are not machine-readable compatibility
surfaces. Scripts should use `--output-format json`, `stream-json`, or `--report brief`.

## Public-alpha upgrade

On first start, Bonsai imports the `v0.1.0-alpha.1` `sessions.toml` or legacy
`config.toml`, maps the former `opencode-go` connection to `opencode`, preserves the
provider/model/theme/authorization state, moves credentials to the configured credential
store, and writes current state without plaintext secrets.

That alpha did not persist conversation transcripts in SQLite, so there is no alpha
conversation to resume. Transcript resume compatibility begins with the SQLite-backed
releases and is covered by the 1.x database promise above.

## Automatic upgrade backup and rollback

Before migrating an existing SQLite database, Bonsai saves a snapshot under
`$BONSAI_HOME/backups/`. For a versioned database the filename includes the
old and new migration numbers, a timestamp and a unique ID.

```text
$BONSAI_HOME/backups/bonsai-v<from>-before-v<to>-<timestamp>-<uuid>.db
```

`BONSAI_HOME` defaults to `~/.bonsai`. A database without a migration number
uses `unversioned` in place of `v<from>`. Before copying, Bonsai compares
the estimated snapshot size with free space on the backup drive. If space
is short, free space on that drive and retry. A failed migration rolls back
the SQLite transaction and retains the snapshot.

After a successful migration, Bonsai keeps the **two newest migration
snapshots**. If neither passes a SQLite integrity check, it keeps older
copies too. `bonsai doctor` reports the number and total size of generated
snapshots. Use `bonsai doctor --gc` to apply the same retention rule to
existing backups after the current database opens successfully.

Desktop and the CLI share this database. Before switching versions, stop
all Bonsai processes and [back up the entire home directory](#manual-backup-and-recovery).
Running an older binary against a newer schema is unsupported. Restoring
only `bonsai.previous` leaves the database unchanged. Preserve your current
home before restoring a matching backup, since any sessions or changes
saved after that backup will be absent from the restored state.

## Manual backup and recovery

1. Stop every Bonsai process. Do not copy a live `bonsai.db` file without its WAL.
2. Copy the complete `$BONSAI_HOME` directory to a private location. This captures the
   database, config, protected-file credentials, themes, skills, and agents. Keyring
   credentials remain in the operating-system credential store; session-only credentials
   cannot be backed up.
3. Run the new Bonsai version. If startup succeeds, run `bonsai doctor`.
4. To restore, stop Bonsai, preserve the failed/current home directory for diagnosis,
   copy the saved directory back, and remove stale `bonsai.db-wal` and `bonsai.db-shm`
   files if they were not part of the same stopped-state backup.
5. Run `bonsai doctor` again before resuming work.

For a database-only rollback, replace `$BONSAI_HOME/bonsai.db` with the selected file
from `$BONSAI_HOME/backups/` while Bonsai is stopped, remove stale WAL/SHM sidecars, and
then launch the older matching binary. Config written by a newer schema loads
best-effort, but a full home-directory backup is the only supported downgrade boundary.
