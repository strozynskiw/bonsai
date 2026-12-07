import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';

const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { boardColumns, missionSections, cardActivity } = await import(`${dir}/mission.js`);
const { phoneSummary } = await import(`${dir}/view.js`);

const now = Date.now();
const session = (id, extra = {}) => ({ id, updated_at_ms: now - id * 1000, ...extra });
const sessions = [
  session(1, { working: true, pending_interactions: 1 }),
  session(2, { working: true }),
  session(3, { goal_state: 'paused' }),
  session(4, { goal_state: 'complete' }),
  session(5, { goal_state: 'blocked' }),
  session(6, { cost_micros: 0 }),
  session(7, { landed: { outcome: 'merged' } }),
];
const queue = [{ id: 6, text: 'queued task', queued_at_ms: now, level: 'ask' }];
const { columns, olderDone } = boardColumns(sessions, queue, {}, { now, level: 'ask' });
const phone = missionSections(columns, true);
assert.deepEqual(phone.map((s) => s.title), ['Needs you', 'Running', 'Recent']);
assert.deepEqual(phone.map((s) => s.cards.map((c) => c.summary.id)), [[1], [2, 6], [3, 4, 5]]);
// Folding stopped agents into Recent keeps their individual states and actions.
assert.equal(cardActivity(phone[2].cards[0]), 'paused by you');
assert.equal(cardActivity(phone[2].cards[2]), 'blocked');
assert.equal(phone[1].cards[1].queued, true);
assert.equal(olderDone, 1);
const expanded = boardColumns(sessions, queue, {}, { now, showOlder: true, level: 'ask' });
assert.deepEqual(missionSections(expanded.columns, true)[2].cards.map((c) => c.summary.id), [3, 4, 5, 7]);
// Changing viewport preserves the desktop columns and their original order.
assert.deepEqual(missionSections(columns).map((s) => s.title), ['Running', 'Needs you', 'Paused · blocked', 'Done']);
assert.deepEqual(columns.paused.map((c) => c.summary.id), [3, 5]);
assert.equal(new Set(phone.flatMap((s) => s.cards.map((c) => c.summary.id))).size, 6);
assert.ok(missionSections({ needs: [], running: [], paused: [], done: [] }, true).every((s) => s.empty));

assert.equal(phoneSummary({ state: 'running', goal: { state: 'active' }, goalElapsedMs: 842000,
  todos: [{ status: 'completed' }, { status: 'in_progress' }], usage: { cost_micros: 410000 } }),
  'active 14:02 · todos 1/2 · $0.41');
assert.equal(phoneSummary({ state: 'idle', usage: { cost_micros: null } }), 'idle · todos 0/0 · cost unknown');
assert.equal(phoneSummary({ state: 'idle', goal: { state: 'blocked' }, usage: { cost_micros: -1 } }), 'blocked · todos 0/0 · cost unknown');
console.log('phone checks passed');
