import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { inboxEntries, promptKind, ageLabel, entryKey } = await import(`${dir}/inbox.js`);

const sessions = [{ id: 1, title: 'fix-auth' }, { id: 2, title: '' }];
const bash = { kind: 'permission', request_id: 4, command: 'cargo test -p auth', decisions: ['allow_once', 'deny'] };
const write = { kind: 'permission', request_id: 5, command: 'write: src/a.rs [workspace-write]', decisions: ['allow_once', 'deny'] };
const question = { kind: 'question', request_id: 1, prompt: 'Keep the column?', options: [{ label: 'Keep' }] };

// Oldest first by when the page first saw them; a later refresh keeps ages.
const seen = new Map();
let waiting = new Map([[1, { runId: 'r1', pending: [bash] }]]);
let entries = inboxEntries(sessions, waiting, seen, 1000);
assert.deepEqual(entries.map((e) => e.key), ['1:4']);
waiting = new Map([[2, { runId: 'r2', pending: [question] }], [1, { runId: 'r1', pending: [bash, write] }]]);
entries = inboxEntries(sessions, waiting, seen, 5000);
assert.deepEqual(entries.map((e) => e.key), ['1:4', '1:5', '2:1']);
assert.equal(entries[0].seenAt, 1000, 'a prompt keeps its first-seen time');
assert.equal(entries[2].title, 'Session 2');
assert.equal(entries[2].runId, 'r2', 'each answer is bound to its own run');

// Answered prompts are forgotten.
inboxEntries(sessions, new Map([[2, { runId: 'r2', pending: [question] }]]), seen, 6000);
assert.deepEqual([...seen.keys()], [entryKey(2, question)]);

assert.equal(promptKind(bash), 'bash');
assert.equal(promptKind(write), 'write');
assert.equal(promptKind(question), 'question');
assert.equal(promptKind({ kind: 'web_domain', host: 'docs.rs' }), 'web');
assert.equal(promptKind({ kind: 'sandbox', command: 'ls' }), 'sandbox');

assert.equal(ageLabel(2000), 'now');
assert.equal(ageLabel(12_000), '12 s ago');
assert.equal(ageLabel(3 * 60_000), '3 min ago');
assert.equal(ageLabel(2 * 3_600_000), '2 h ago');
