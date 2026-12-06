import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { listAlerts, sessionAlerts, alertText } = await import(`${dir}/notify.js`);

const s = (id, extra = {}) => ({ id, updated_at_ms: 1, working: false, pending_interactions: 0, goal_state: null, ...extra });
const kinds = (alerts) => alerts.map((a) => [a.id, a.kind]);

// First load alerts nothing.
assert.deepEqual(listAlerts(null, [s(1, { pending_interactions: 1 })], null), []);
// New prompt on a listed session; a run ending; a goal run ending blocked.
const prev = [s(1, { working: true }), s(2, { working: true }), s(3, { working: true }), s(4)];
const next = [s(1, { working: true, pending_interactions: 1 }), s(2), s(3, { goal_state: 'blocked' }), s(4)];
assert.deepEqual(kinds(listAlerts(prev, next, null)), [[1, 'approval'], [2, 'done'], [3, 'failed']]);
// The open session is skipped: its stream reports sooner.
assert.deepEqual(kinds(listAlerts(prev, next, 1)), [[2, 'done'], [3, 'failed']]);
// Unchanged lists and new sessions alert nothing.
assert.deepEqual(listAlerts(next, next, null), []);
assert.deepEqual(listAlerts([], [s(9, { pending_interactions: 1 })], null), []);
// Stopping with a prompt open is the prompt, not "done".
assert.deepEqual(kinds(listAlerts([s(1, { working: true })], [s(1, { working: false, pending_interactions: 1 })], null)), [[1, 'approval']]);

// Open session: new request ids alert once, by kind; switching sessions alerts nothing.
const before = { id: 5, pending: ['a'], running: true };
const after = { id: 5, pending: [{ request_id: 'a', kind: 'permission' }, { request_id: 'b', kind: 'question' }], running: true, outcome: null };
assert.deepEqual(kinds(sessionAlerts(before, after)), [[5, 'question']]);
assert.deepEqual(sessionAlerts(null, after), []);
assert.deepEqual(sessionAlerts({ ...before, id: 4 }, after), []);
// Run ends: completed → done, anything else → failed; with prompts open, no end alert.
assert.deepEqual(kinds(sessionAlerts(before, { id: 5, pending: [], running: false, outcome: 'completed' })), [[5, 'done']]);
assert.deepEqual(kinds(sessionAlerts(before, { id: 5, pending: [], running: false, outcome: 'blocked' })), [[5, 'failed']]);
assert.deepEqual(kinds(sessionAlerts(before, { id: 5, pending: [], running: false, outcome: null })), [[5, 'done']]);
// Keys are unique per prompt so the notifier never repeats one.
assert.notEqual(listAlerts(prev, next, null)[0].key, listAlerts(next, [s(1, { working: true, pending_interactions: 2 })], null)[0].key);

// Text names the session and the situation, never the command.
assert.equal(alertText({ id: 1, kind: 'approval' }, 'fix auth'), 'fix auth needs your approval');
assert.equal(alertText({ id: 1, kind: 'failed' }, 'Session 1'), 'Session 1 stopped without finishing');
console.log('notify checks passed');
