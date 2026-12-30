import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { sessionMeta, sessionTitle, relative } = await import(`${dir}/view.js`);
const now = 10 * 3600_000;
const waiting = { working: true, pending_interactions: 2 };
assert.deepEqual(sessionMeta(waiting, null, now), { dot: 'attention', tone: 'attention', text: '2 approvals' });
assert.equal(sessionMeta({ ...waiting, pending_questions: 2 }, null, now).text, '2 questions');
assert.equal(sessionMeta({ ...waiting, pending_questions: 1 }, null, now).text, '2 requests');
assert.equal(sessionMeta(waiting, { pending: [], running: true }, now).dot, 'running');
assert.equal(sessionTitle({ id: 7, title: '' }), 'Session 7');
assert.equal(sessionTitle({ id: 8, forked_from: 7, title: '' }), 'Fork 8 · from 7');
assert.equal(sessionTitle({ id: 8, forked_from: 7, title: 'Alternative' }), 'Alternative');
assert.equal(sessionTitle({ id: 7, title: ' fix-auth ' }), 'fix-auth');
assert.deepEqual(sessionMeta({ id: 1 }, { pending: [{ kind: 'permission' }], running: true, goal: null }, now), { dot: 'attention', tone: 'attention', text: 'approval' });
assert.equal(sessionMeta({ id: 1 }, { pending: [{ kind: 'question' }], running: true }, now).text, 'question');
assert.deepEqual(sessionMeta({ id: 1, working: true, run_started_at_ms: now - 180_000 }, null, now), { dot: 'running', tone: '', text: '3m' });
assert.equal(sessionMeta({ id: 1, goal_state: 'paused', updated_at_ms: now }, null, now).text, 'paused');
assert.equal(sessionMeta({ id: 1, goal_state: 'budget-limited' }, null, now).text, 'budget');
assert.equal(sessionMeta({ id: 1, updated_at_ms: now - 2 * 3600_000 }, null, now).text, '2h');
// The open session's streamed state wins over a stale list entry.
assert.equal(sessionMeta({ id: 1, working: true, updated_at_ms: now }, { pending: [], running: false, goal: null }, now).text, 'now');
assert.equal(relative(20 * 86400_000), '2w');
console.log('sidebar checks passed');

const { matchesSessionScope } = await import(`${dir}/sidebar.js`);
assert.equal(matchesSessionScope({}, 'all'),true);
assert.equal(matchesSessionScope({working:true,pending_interactions:1},'needs'),true);
assert.equal(matchesSessionScope({working:true,pending_interactions:1},'running'),false);
assert.equal(matchesSessionScope({working:true},'running'),true);
assert.equal(matchesSessionScope({queued:true},'running'),false);
assert.equal(matchesSessionScope({working:false},'needs'),false);
assert.equal(matchesSessionScope({},'unknown'),true);

// Two projects can have the same session id. Local live status only replaces
// the corresponding local snapshot, and closed projects cannot report work.
const { workCounts } = await import(dir + '/sidebar.js');
const peer = {label:'other',agents:[{id:1,working:true},{id:2,queued:true},{id:3,working:true,pending_interactions:2}]};
const peers = [peer,{...peer,current:true},{...peer,saved:true},{...peer,loading:true}];
const local = [{id:1,working:true},{id:2,queued:true},{id:3}];
assert.deepEqual(workCounts(local, peers), { running:2, pending:2 });
assert.deepEqual(workCounts(local, peers, {id:1,running:true,pending:[{kind:'permission'}]}), { running:1, pending:3 });
assert.deepEqual(workCounts(local, peers, {id:1,running:false,pending:[]}), { running:1, pending:2 });
assert.deepEqual(workCounts([], undefined, {id:4,running:true,pending:[]}), { running:1, pending:0 });
