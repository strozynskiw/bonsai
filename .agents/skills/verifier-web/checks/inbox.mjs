import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { InboxState, inboxEntries, promptKind, ageLabel, entryKey, pendingCount, needsInbox } = await import(`${dir}/inbox.js`);

const sessions = [{ id: 1, title: 'fix-auth' }, { id: 2, title: '' }];
const bash = { kind: 'permission', request_id: 4, command: 'cargo test -p auth', decisions: ['allow_once', 'deny'] };
const write = { kind: 'permission', request_id: 5, command: 'write: src/a.rs [workspace-write]', decisions: ['allow_once', 'deny'] };
const question = { kind: 'question', request_id: 1, prompt: 'Keep the column?', options: [{ label: 'Keep' }] };

// Oldest first by when the page first saw them; a later refresh keeps ages.
const seen = new Map();
let waiting = new Map([[1, { runId: 'r1', pending: [bash] }]]);
let entries = inboxEntries(sessions, waiting, seen, 1000);
assert.deepEqual(entries.map((e) => e.key), ['1:r1:4']);
waiting = new Map([[2, { runId: 'r2', pending: [question] }], [1, { runId: 'r1', pending: [bash, write] }]]);
entries = inboxEntries(sessions, waiting, seen, 5000);
assert.deepEqual(entries.map((e) => e.key), ['1:r1:4', '1:r1:5', '2:r2:1']);
assert.equal(entries[0].seenAt, 1000, 'a prompt keeps its first-seen time');
assert.equal(entries[2].title, 'Session 2');
assert.equal(entries[2].runId, 'r2', 'each answer is bound to its own run');

// Answered prompts are forgotten.
inboxEntries(sessions, new Map([[2, { runId: 'r2', pending: [question] }]]), seen, 6000);
assert.deepEqual([...seen.keys()], [entryKey(2, question, 'r2')]);

// Reusing a prompt id in another run cannot reuse the old decision closure.
assert.notEqual(entryKey(1, bash, 'r1'), entryKey(1, bash, 'r3'));
entries = inboxEntries(sessions, new Map([[2, { runId: 'r3', pending: [question] }]]), seen, 7000);
assert.equal(entries[0].seenAt, 7000, 'a new run starts a new prompt age');

const ages = new Map();
const counted = [{ id: 1, pending_interactions: 1 }];
const known = new Map([[1, { runId: 'r1', pending: [bash] }]]);
inboxEntries(counted, known, ages, 1000);
inboxEntries(counted, new Map(), ages, 2000);
assert.equal(inboxEntries(counted, known, ages, 3000)[0].seenAt, 1000, 'a temporary outage preserves oldest-first age');
inboxEntries([{ id: 1, pending_interactions: 0 }], new Map(), ages, 4000);
assert.equal(ages.size, 0, 'confirmed closure prunes retained ages');

const cache = new InboxState();
const needs = [{ id: 1, pending_interactions: 1 }, { id: 2, pending_interactions: 1 }];
assert.equal(pendingCount(needs), 2);
assert.equal(pendingCount(needs, { id: 1, pending: [] }), 1, 'a live answer supersedes stale list metadata');
assert.equal(pendingCount(needs, { id: 1, pending: [bash, question] }), 3, 'no double counting');
assert.equal(pendingCount(needs, { id: 3, pending: [write] }), 3, 'new session before first poll');
assert.equal(needsInbox(2, 1, false), true, 'reach prompts outside this chat');
assert.equal(needsInbox(2, 2, false), false, 'stay in chat if all prompts are here');
assert.equal(needsInbox(1, 0, true), true);
assert.equal(needsInbox(0, 0, false), false);
const snapshot = { run_id: 'r1', pending: [bash] };
assert.match(cache.status([]).text, /Checking/);
const first = cache.begin(needs);
assert.deepEqual(first.ids, [1, 2]);
assert.match(cache.status(needs).text, /Checking/, 'the board knows prompts exist before their bodies arrive');
cache.finish(first.generation, [[1, snapshot], [2, null]]);
assert.equal(cache.waiting.size, 1, 'one failed agent does not hide another agent’s prompt');
assert.equal(cache.status(needs).text, 'Could not load prompts from 1 agent.');
assert.equal(cache.status(needs).retry, true);

const older = cache.begin(needs);
assert.equal(cache.begin([...needs].reverse()), null, 'polling does not starve a slow fetch of the same prompts');
cache.checkList();
assert.equal(cache.waiting.size, 0, 'returning to the board hides stale decision cards');
const newer = cache.begin(needs);
assert.equal(cache.finish(older.generation, [[2, snapshot]]), false, 'late refreshes cannot replace newer ones');
cache.finish(newer.generation, [[1, snapshot], [2, { run_id: 'r2', pending: [question] }]]);
assert.equal(cache.status(needs).text, '');
assert.equal(cache.status(needs).retry, false, 'a successful retry clears the error');

const beforeAnswer = cache.begin(needs);
cache.answered({ sessionId: 1, runId: 'r1', request: bash });
assert.equal(cache.waiting.has(1), false);
assert.equal(cache.finish(beforeAnswer.generation, [[1, snapshot]]), false, 'a pre-answer snapshot cannot resurrect an answered prompt');
assert.equal(cache.waiting.has(2), true, 'answering keeps other agents’ cards');

const nextRun = cache.begin(needs);
cache.finish(nextRun.generation, [[1, { run_id: 'r3', pending: [bash, write] }]]);
cache.answered({ sessionId: 1, runId: 'r1', request: bash });
assert.equal(cache.waiting.get(1).pending.length, 2, 'an old answer cannot remove the same prompt id from a new run');
cache.answered({ sessionId: 1, runId: 'r3', request: bash });
assert.deepEqual(cache.waiting.get(1).pending, [write], 'answering preserves other prompts on the same agent');

cache.begin([]);
assert.equal(cache.waiting.size, 0, 'agents that no longer wait are removed before the next fetch');
assert.equal(cache.status([]).text, '', 'only a known empty list can show Nothing needs you');
cache.failList();
assert.equal(cache.status([]).retry, true, 'a failed list fetch cannot claim the inbox is empty');
cache.checkList();
const home = cache.begin(needs);
assert.match(cache.status(needs).text, /Checking/, 'returning home checks prompts immediately');
cache.finish(home.generation, [[1, { run_id: null, pending: [bash] }], [2, { pending: [] }]]);
assert.equal(cache.waiting.size, 0, 'prompts without a run cannot offer an unbound answer');
assert.equal(cache.status(needs).retry, true);

// A same-count replacement in the list retires stale controls even before
// the new snapshot arrives. It must not be hidden by an older fetch.
const listed = (run, id) => [{ id: 1, pending_interactions: 1, pending_requests: [{ run_id: run, request_id: id }] }];
const initial = cache.begin(listed('r1', 4));
cache.finish(initial.generation, [[1, snapshot]]);
const slow = cache.begin(listed('r1', 4));
const replacement = cache.begin(listed('r2', 4));
assert.ok(replacement);
assert.equal(cache.waiting.size, 0);
assert.equal(cache.finish(slow.generation, [[1, snapshot]]), false);
cache.finish(replacement.generation, [[1, { run_id: 'r2', pending: [bash] }]]);
assert.equal(cache.waiting.size, 1);
cache.begin(listed('r2', 5));
assert.equal(cache.waiting.size, 0);

assert.equal(promptKind(bash), 'bash');
assert.equal(promptKind(write), 'write');
assert.equal(promptKind(question), 'question');
assert.equal(promptKind({ kind: 'web_domain', host: 'docs.rs' }), 'web');
assert.equal(promptKind({ kind: 'sandbox', command: 'ls' }), 'sandbox');

assert.equal(ageLabel(2000), 'now');
assert.equal(ageLabel(12_000), '12 s ago');
assert.equal(ageLabel(3 * 60_000), '3 min ago');
assert.equal(ageLabel(2 * 3_600_000), '2 h ago');

// Selecting sessions and computing the refresh key share one snapshot.
{
  let reads = 0;
  const rows = Array.from({ length: 128 }, (_, id) => ({
    id, pending_requests: id === 7 ? [{ run_id: 'r1', request_id: 4 }] : [],
    get pending_interactions() { reads++; return this.pending_requests.length; },
  }));
  const state = new InboxState();
  assert.deepEqual(state.begin(rows).ids, [7]);
  assert.equal(reads, rows.length, 'inactive sessions should only be inspected once');
}
