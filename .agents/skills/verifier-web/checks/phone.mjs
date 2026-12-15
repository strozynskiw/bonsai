import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';

const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { boardColumns, missionSections, cardActivity } = await import(`${dir}/mission.js`);
const { runSummary } = await import(`${dir}/view.js`);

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
assert.deepEqual(phone.map((s) => s.title), ['Running', 'Recent']);
assert.deepEqual(phone.map((s) => s.cards.map((c) => c.summary.id)), [[2, 6], [3, 4, 5]]);
// Folding stopped agents into Recent keeps their individual states and actions.
assert.equal(cardActivity(phone[1].cards[0]), 'paused by you');
assert.equal(cardActivity(phone[1].cards[2]), 'blocked');
assert.equal(phone[0].cards[1].queued, true);
assert.equal(olderDone, 1);
const expanded = boardColumns(sessions, queue, {}, { now, showOlder: true, level: 'ask' });
assert.deepEqual(missionSections(expanded.columns, true)[1].cards.map((c) => c.summary.id), [3, 4, 5, 7]);
// The inbox owns decisions at either viewport width.
assert.deepEqual(missionSections(columns).map((s) => s.title), ['Running', 'Paused · blocked', 'Done']);
assert.deepEqual(columns.paused.map((c) => c.summary.id), [3, 5]);
assert.equal(new Set(phone.flatMap((s) => s.cards.map((c) => c.summary.id))).size, 5);
assert.ok(missionSections({ needs: [], running: [], paused: [], done: [] }, true).every((s) => s.empty));

assert.deepEqual(runSummary({ state: 'running', goal: { state: 'active' }, goalElapsedMs: 842000,
  todos: [{ status: 'completed' }, { status: 'in_progress' }], usage: { cost_micros: 410000 } }),
  { status: 'goal active 14:02', detail: 'todos 1/2 · $0.41' });
assert.deepEqual(runSummary({ state: 'idle', usage: { cost_micros: null } }), { status: 'idle', detail: 'cost unknown' });
const saved = { state: 'unloaded', usage: { cost_micros: 410000 } };
assert.equal(runSummary(saved).status, 'Loading…');
assert.deepEqual(runSummary(saved, { dormant: true }), { status: 'Reply to resume', detail: '$0.41' });
assert.equal(runSummary(saved, { readOnly: true }).status, 'Read-only');
for (const state of ['queued', 'held', 'starting']) {
  assert.equal(runSummary(saved, { readOnly: true, dormant: true }, { state }).status, state);
}
assert.equal(runSummary({ ...saved, goal: { state: 'paused' } }, { dormant: true }).status, 'goal paused');
assert.deepEqual(runSummary({ state: 'idle', goal: { state: 'blocked' }, usage: { cost_micros: -1 } }), { status: 'goal blocked', detail: 'cost unknown' });

assert.deepEqual(runSummary({ state: 'idle', todos: [{ status: 'completed' }, { status: 'cancelled' }], usage: { cost_micros: 0 } }),
  { status: 'idle', detail: 'todos 1/2 · 1 cancelled · $0.00' });
console.log('phone checks passed');
