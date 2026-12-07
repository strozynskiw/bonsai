import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { boardColumns, agentsBusy, landable, nextToStart, pruneQueue, isHeld } = await import(`${dir}/mission.js`);

const now = 1_000_000_000_000;
const s = (id, extra = {}) => ({ id, title: null, updated_at_ms: now - 1000, cost_micros: 10, working: false, pending_interactions: 0, goal_state: null, ...extra });
const sessions = [
  s(1, { pending_interactions: 2, working: true, loaded: true }),
  s(2, { working: true }),
  s(3, { goal_state: 'paused' }),
  s(4, { goal_state: 'budget-limited' }),
  s(5, { goal_state: 'complete' }),
  s(6),
  s(7, { updated_at_ms: now - 2 * 24 * 3600 * 1000 }),
  s(8, { cost_micros: 0 }),
  s(9, { cost_micros: 0 }),
];
const queue = [
  { id: 9, text: 'second', goal: false, queued_at_ms: 20 },
  { id: 8, text: 'first', goal: true, queued_at_ms: 10 },
];
const ids = (cards) => cards.map((c) => c.summary.id);

const { columns, olderDone } = boardColumns(sessions, queue, { 6: 'fix the parser' }, { now });
assert.deepEqual(ids(columns.needs), [1]);
assert.deepEqual(ids(columns.running), [2, 8, 9]);
assert.deepEqual(columns.running.map((c) => c.queued), [false, true, true]);
assert.equal(columns.running[1].brief, 'first');
assert.deepEqual(ids(columns.paused), [3, 4]);
assert.deepEqual(ids(columns.done), [5, 6]);
assert.equal(columns.done[1].brief, 'fix the parser');
assert.equal(olderDone, 1);
assert.deepEqual(ids(boardColumns(sessions, queue, {}, { now, showOlder: true }).columns.done), [5, 6, 7]);

assert.equal(agentsBusy(sessions), true);
assert.equal(agentsBusy([s(1, { pending_interactions: 1 })]), true);
assert.equal(agentsBusy([s(1), s(2)]), false);
// With a limit, busy means every slot works: sessions 1 and 2 use two of three.
assert.equal(agentsBusy(sessions, 3), false);
assert.equal(agentsBusy(sessions, 2), true);
assert.equal(nextToStart(sessions, queue, 'ask', 3).id, 8);
assert.equal(nextToStart(sessions, queue, 'ask', 2), null);
// Worktree work lands only once its agent is idle.
assert.equal(landable(s(1, { worktree: { id: 'r', state: 'ready' } })), true);
assert.equal(landable(s(1, { worktree: { id: 'r', state: 'active' }, working: true })), false);
assert.equal(landable(s(1, { worktree: { id: 'r', state: 'active' }, pending_interactions: 1 })), false);
assert.equal(landable(s(1)), false);
assert.equal(nextToStart(sessions, queue, 'ask'), null);
const idle = sessions.map((x) => ({ ...x, working: false, pending_interactions: 0 }));
assert.equal(nextToStart(idle, queue, 'ask').id, 8);
assert.equal(nextToStart(idle, [], 'ask'), null);

// Entries for vanished sessions or ones that already ran are dropped.
assert.deepEqual(pruneQueue(queue, sessions).map((e) => e.id), [9, 8]);
assert.deepEqual(pruneQueue(queue, [s(9, { cost_micros: 5 }), s(8, { cost_micros: 0 })]).map((e) => e.id), [8]);
assert.deepEqual(pruneQueue(queue, [s(8, { cost_micros: 0, working: true })]).map((e) => e.id), []);
console.log('mission checks passed');

// Autonomy raised after queueing holds the oldest entry (and so the queue).
const leveled = [{ id: 8, text: 'a', goal: false, queued_at_ms: 10, level: 'balanced' }, { id: 9, text: 'b', goal: false, queued_at_ms: 20, level: 'yolo' }];
assert.equal(nextToStart(idle, leveled, 'balanced').id, 8);
assert.equal(nextToStart(idle, leveled, 'ask').id, 8); // lowered: fine
assert.equal(nextToStart(idle, leveled, 'yolo'), null); // raised: held, 9 waits behind it
assert.equal(nextToStart(idle, leveled, null), null); // unknown: held
assert.equal(nextToStart(idle, leveled, 'bogus'), null);
assert.equal(isHeld({ id: 1 }, 'ask'), false); // legacy entry counts as ask
assert.equal(isHeld({ id: 1 }, 'conservative'), true);
const held = boardColumns(idle, leveled, {}, { now, level: 'auto-accept' }).columns.running;
assert.deepEqual(held.map((c) => [c.summary.id, c.held]), [[8, true], [9, false]]);
console.log('mission hold checks passed');

// Card details: the activity line, the model label and today's totals.
{
  const { cardActivity, modelLabel, todayUsage } = await import(`${dir}/mission.js`);
  const card = (column, summary, extra = {}) => ({ column, summary: s(9, summary), queued: false, held: false, brief: '', ...extra });
  assert.equal(cardActivity(card('needs', { pending_interactions: 2 })), '? waiting on you · 2 prompts');
  assert.equal(cardActivity(card('paused', { goal_state: 'paused' })), 'paused by you');
  assert.equal(cardActivity(card('paused', { goal_state: 'budget-limited' })), 'budget-limited');
  assert.equal(cardActivity(card('running', { working: true })), '▸ working');
  assert.equal(cardActivity(card('running', {}, { queued: true })), 'queued · starts when a slot frees');
  assert.equal(cardActivity(card('done', { goal_state: 'complete' })), '✓ goal complete');
  assert.equal(cardActivity(card('done', { worktree: { id: 1, state: 'ready' } })), 'changes wait in its worktree');
  assert.equal(cardActivity(card('done', {})), '');

  assert.equal(modelLabel('mimo-coding-plan/mimo-v2.5'), 'mimo-v2.5');
  assert.equal(modelLabel('gpt-5.5'), 'gpt-5.5');
  assert.equal(modelLabel(null), '');

  const noon = new Date(2026, 11, 7, 12).getTime();
  const today = todayUsage([s(1, { updated_at_ms: noon - 60_000, cost_micros: 410000 }), s(2, { updated_at_ms: noon - 1000, cost_micros: null }), s(3, { updated_at_ms: noon - 86_400_000 })], noon);
  assert.deepEqual(today, { agents: 2, cost_micros: 410000, unpriced: 1 });
  assert.deepEqual(todayUsage([s(2, { updated_at_ms: noon, cost_micros: null })], noon), { agents: 1, cost_micros: null, unpriced: 1 });
}

// New agent isolation (BACKLOG #6): auto sends nothing; the forced choices
// reach the resume call, and a queued entry keeps its choice.
{
  const { ISOLATIONS, resumeOptions } = await import(`${dir}/mission.js`);
  assert.deepEqual(ISOLATIONS.map(([value]) => value), ['auto', 'worktree', 'checkout']);
  assert.deepEqual(resumeOptions('auto'), {});
  assert.deepEqual(resumeOptions(undefined), {});
  assert.deepEqual(resumeOptions('worktree'), { isolation: 'worktree' });
  assert.deepEqual(resumeOptions('checkout'), { isolation: 'checkout' });
  assert.deepEqual(resumeOptions('container'), {});
  const entry = { id: 9, text: 't', goal: false, queued_at_ms: 1, level: 'ask', isolation: 'worktree' };
  assert.equal(nextToStart([], [entry], 'ask', 2)?.isolation, 'worktree');
  console.log('isolation ok');
}

// Landed worktrees (BACKLOG #10): the card says what happened, and a
// finished landed agent folds under "Show older" even when it is recent.
{
  const { landedLabel } = await import(`${dir}/mission.js`);
  assert.equal(landedLabel({ outcome: 'merged' }), 'Merged into the checkout');
  assert.equal(landedLabel({ outcome: 'kept', branch: 'bonsai/kept-1' }), 'Kept as bonsai/kept-1');
  assert.equal(landedLabel({ outcome: 'kept', branch: null }), 'Kept as a branch');
  assert.equal(landedLabel({ outcome: 'discarded' }), 'Worktree discarded');
  assert.equal(landedLabel(null), '');
  const recent = [
    s(20, { landed: { outcome: 'merged' } }),
    s(21),
    s(22, { landed: { outcome: 'kept', branch: 'b' }, working: true }),
  ];
  const folded = boardColumns(recent, [], {}, { now });
  assert.deepEqual(folded.columns.done.map((c) => c.summary.id), [21]);
  assert.equal(folded.olderDone, 1);
  // Running again after a landing: still on the board.
  assert.deepEqual(folded.columns.running.map((c) => c.summary.id), [22]);
  const shown = boardColumns(recent, [], {}, { now, showOlder: true });
  assert.deepEqual(shown.columns.done.map((c) => c.summary.id), [20, 21]);
  console.log('landed ok');
}
