import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { buildCommands, filterCommands } = await import(`${dir}/palette.js`);

const calls = [];
const act = new Proxy({}, { get: (_, name) => (...args) => calls.push([name, ...args]) });
const levels = ['ask', 'balanced', 'yolo'].map((id) => ({ id, label: id, summary: `${id} summary` }));

const ctx = (session, extra = {}) => ({
  session,
  sessions: [{ id: 1, title: 'fix auth', meta: '3m' }, { id: 2, title: 'Session 2', meta: '1h' }],
  autonomy: { level: 'balanced', levels },
  mac: true,
  ...extra,
});
const ids = (commands) => commands.map((c) => c.id);

// Idle session with an active goal and changes.
const idle = buildCommands(ctx({ id: 2, running: false, readOnly: false, stopping: false, goalState: 'active', hasChanges: true }), act);
assert.deepEqual(ids(idle), ['review', 'focus', 'goal-edit', 'goal-pause', 'goal-clear', 'fork', 'rewind', 'plan-open', 'mode-planning', 'export-markdown', 'export-json', 'new', 'settings', 'plans', 'home', 'autonomy-ask', 'autonomy-balanced', 'autonomy-yolo', 'session-1']);
assert.equal(idle.find((c) => c.id === 'autonomy-balanced').detail, 'current');

// Running: stop is first; paused goal offers resume; no changes, no review.
const running = buildCommands(ctx({ id: 2, running: true, readOnly: false, stopping: false, goalState: 'paused', hasChanges: false }), act);
assert.deepEqual(ids(running).slice(0, 5), ['stop', 'focus', 'goal-edit', 'goal-resume', 'goal-clear']);
assert.equal(running[0].detail, '⌘.');

// Stopping hides stop; read-only hides every session action; no goal → "Set a goal".
assert.ok(!ids(buildCommands(ctx({ id: 2, running: true, readOnly: false, stopping: true, goalState: null, hasChanges: false }), act)).includes('stop'));
const ro = buildCommands(ctx({ id: 2, running: true, readOnly: true, stopping: false, goalState: 'active', hasChanges: true }), act);
assert.deepEqual(ids(ro), ['rewind', 'plan-open', 'export-markdown', 'export-json', 'new', 'settings', 'plans', 'home', 'autonomy-ask', 'autonomy-balanced', 'autonomy-yolo', 'session-1']);
const noGoal = buildCommands(ctx({ id: 2, running: false, readOnly: false, stopping: false, goalState: null, hasChanges: false }), act);
assert.equal(noGoal.find((c) => c.id === 'goal-edit').label, 'Set a goal');

// One allowed level → no autonomy rows; no session → new + all sessions.
const capped = buildCommands(ctx(null, { autonomy: { level: 'ask', levels: levels.slice(0, 1) }, mac: false }), act);
assert.deepEqual(ids(capped), ['new', 'settings', 'plans', 'session-1', 'session-2']);
assert.deepEqual(ids(filterCommands(capped, 'density')), ['settings']);

// Runs call through.
idle.find((c) => c.id === 'goal-pause').run();
idle.find((c) => c.id === 'autonomy-yolo').run();
idle.find((c) => c.id === 'autonomy-balanced').run(); // current: no call
idle.find((c) => c.id === 'session-1').run();
assert.deepEqual(calls, [['goal', 'pause'], ['autonomy', 'yolo'], ['select', 1]]);
capped.find((c) => c.id === 'settings').run();
assert.deepEqual(calls.at(-1), ['settings']);

// Filtering: every word must match; label prefix first, then word starts.
assert.deepEqual(ids(filterCommands(idle, 'yolo')), ['autonomy-yolo']);
assert.deepEqual(ids(filterCommands(idle, 'goal')), ['goal-edit', 'goal-pause', 'goal-clear']);
assert.deepEqual(ids(filterCommands(idle, 'pa go')), ['goal-pause']);
assert.deepEqual(ids(filterCommands(idle, 'auth')), ['session-1']);
assert.deepEqual(ids(filterCommands(idle, '#1')), ['session-1']);
assert.deepEqual(ids(filterCommands(idle, 'diff')), ['review']);
assert.deepEqual(ids(filterCommands(idle, 'zzz')), []);
assert.equal(filterCommands(idle, '').length, idle.length);
assert.deepEqual(ids(filterCommands(running, 'st')).slice(0, 1), ['stop']);
// Regex metacharacters in the query are literal.
assert.deepEqual(ids(filterCommands(idle, '(')), []);
// Waiting for the busy checkout: the move is offered, and only then.
const waiting = buildCommands(ctx({ id: 2, running: false, readOnly: true, stopping: false, goalState: null, hasChanges: false, canMoveToWorktree: true }), act);
assert.equal(ids(waiting)[0], 'worktree-continue');
waiting[0].run();
assert.deepEqual(calls.at(-1), ['continueInWorktree']);
assert.ok(!ids(ro).includes('worktree-continue'));
assert.ok(!ids(idle).includes('worktree-continue'));
console.log('palette checks passed');

// Export (BACKLOG #11): a read, so offered read-only too, and never
// without an open session.
{
  const exported = (cmds) => ids(cmds).filter((id) => id.startsWith('export-'));
  assert.deepEqual(exported(idle), ['export-markdown', 'export-json']);
  assert.deepEqual(exported(ro), ['export-markdown', 'export-json']);
  assert.deepEqual(exported(buildCommands(ctx(null), act)), []);
  idle.find((c) => c.id === 'export-json').run();
  assert.deepEqual(calls.at(-1), ['exportSession', 'json']);
  assert.deepEqual(ids(filterCommands(idle, 'download md')), ['export-markdown']);
  const { downloadName } = await import(`${dir}/api.js`);
  assert.equal(downloadName('attachment; filename="bonsai-session-7.md"', 'x.md'), 'bonsai-session-7.md');
  assert.equal(downloadName('attachment; filename="../etc/passwd"', 'x.md'), 'x.md');
  assert.equal(downloadName(null, 'x.json'), 'x.json');
  console.log('export ok');
}

// Plan canvas (BACKLOG #15): open it always; switch agents and start from
// the plan only while idle and writable.
{
  const base = { id: 2, running: false, readOnly: false, stopping: false, goalState: null, hasChanges: false };
  const planning = buildCommands(ctx({ ...base, mode: 'planning', hasPlan: true }), act);
  assert.deepEqual(ids(planning).filter((id) => /^(plan|mode)-/.test(id)), ['plan-open', 'mode-coding', 'plan-start']);
  planning.find((c) => c.id === 'plan-start').run();
  assert.deepEqual(calls.at(-1), ['startPlan', null]);
  planning.find((c) => c.id === 'mode-coding').run();
  assert.deepEqual(calls.at(-1), ['setMode', 'coding']);
  const busy = buildCommands(ctx({ ...base, running: true, mode: 'planning', hasPlan: true }), act);
  assert.deepEqual(ids(busy).filter((id) => /^(plan|mode)-/.test(id)), ['plan-open']);
  const empty = buildCommands(ctx({ ...base, mode: 'coding', hasPlan: false }), act);
  assert.deepEqual(ids(empty).filter((id) => /^(plan|mode)-/.test(id)), ['plan-open', 'mode-planning']);
  assert.equal(empty.find((c) => c.id === 'plan-open').detail, 'no plan yet');
  console.log('plan palette ok');
}
