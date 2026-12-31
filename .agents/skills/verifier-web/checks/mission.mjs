import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { boardColumns, agentsBusy, landable, isHeld } = await import(`${dir}/mission.js`);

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

// The board filter covers older work and session metadata, independent of
// the queue and approval inbox, which always consume the complete list.
{
  const agents = [
    s(1, {working:true, pending_interactions:1, title:'Schema update'}),
    s(2, {title:'Parser', goal_objective:'Fix newlines', model:'acme/Small'}),
    s(3, {landed:{outcome:'merged'}, title:'Release notes'}),
    s(4, {updated_at_ms:now - 2*86400000, model:'acme/large'}),
    s(5, {updated_at_ms:now - 2*86400000, worktree:{state:'ready'}}),
    s(8),
  ];
  const filtered = query => boardColumns(agents, queue, {4:'Deploy preview'}, {now, query});
  assert.deepEqual(ids(filtered(' SCHEMA ').columns.needs), [1]);
  assert.deepEqual(ids(filtered(' #1 ').columns.needs), [1]);
  assert.deepEqual(ids(filtered('#4').columns.done), [4]);
  assert.deepEqual(ids(filtered('newLines').columns.done), [2]);
  assert.deepEqual(ids(filtered('small').columns.done), [2]);
  assert.deepEqual(ids(filtered('release').columns.done), [3]);
  assert.deepEqual(ids(filtered('deploy').columns.done), [4]);
  assert.deepEqual(ids(filtered('session 5').columns.done), [5]);
  assert.deepEqual(ids(filtered('first').columns.running), [8]);
  assert.deepEqual(ids(filtered('   ').columns.done), [2,5]);
  assert.equal(filtered('').olderDone, 2);
  assert.equal(filtered('absent').olderDone, 0);
  assert.ok(Object.values(filtered('absent').columns).every(cards => !cards.length));
  assert.equal(agentsBusy(agents), true);
  assert.equal(agents[0].pending_interactions, 1);
}

// A denied request has no active goal, but its run is blocked, not done.
{
  const statuses = ['blocked', 'budget_exhausted', 'failed', 'interrupted'];
  const stopped = statuses.map((completion_status, i) => s(20+i, { completion_status }));
  const old = s(24, { completion_status:'failed', updated_at_ms:now - 2*86400000 });
  const result = boardColumns([...stopped, old, s(25, {completion_status:'unverified'})], [], {}, {now});
  const { cardActivity } = await import(`${dir}/mission.js`);
  assert.deepEqual(result.columns.paused.map(cardActivity), ['Run blocked', 'Budget exhausted', 'Run failed', 'Run interrupted']);
  assert.deepEqual(ids(result.columns.done), [25]);
  assert.equal(result.olderDone, 1);
  assert.deepEqual(ids(boardColumns([old], [], {}, {now, showOlder:true}).columns.paused), [24]);
  assert.equal(boardColumns([s(26, { completion_status:'blocked', working:true })], [], {}, {now}).columns.running.length, 1);
}

assert.equal(agentsBusy(sessions), true);
assert.equal(agentsBusy([s(1, { pending_interactions: 1 })]), true);
assert.equal(agentsBusy([s(1), s(2)]), false);
// With a limit, busy means every slot works: sessions 1 and 2 use two of three.
assert.equal(agentsBusy(sessions, 3), false);
assert.equal(agentsBusy(sessions, 2), true);
// Worktree work lands only once its agent is idle.
assert.equal(landable(s(1, { worktree: { id: 'r', state: 'ready' } })), true);
assert.equal(landable(s(1, { worktree: { id: 'r', state: 'active' }, working: true })), false);
assert.equal(landable(s(1, { worktree: { id: 'r', state: 'active' }, pending_interactions: 1 })), false);
assert.equal(landable(s(1)), false);

// Entries for vanished sessions or ones that already ran are dropped.
console.log('mission checks passed');

{
  const { todoProgress } = await import(`${dir}/mission.js`);
  assert.equal(todoProgress(null), null);
  assert.equal(todoProgress({total:0}), null);
  assert.deepEqual(todoProgress({total:4,completed:1,cancelled:1}), {total:4,completed:1,label:'1 of 4 todos completed · 1 cancelled'});
  assert.equal(todoProgress({total:3,completed:5,cancelled:9}).completed, 3);
  assert.equal(todoProgress({total:3,completed:-1}).completed, 0);
  const saved = boardColumns([s(30,{goal_objective:'Saved objective'})],[],{}, {now}).columns.done[0];
  assert.equal(saved.brief,'Saved objective');
  const prepared = boardColumns([s(31,{goal_state:'active',goal_objective:'Ready goal'})],[],{}, {now});
  assert.equal(prepared.columns.done.length,0);
  assert.equal(prepared.columns.paused[0].summary.id,31);
  const { cardActivity } = await import(`${dir}/mission.js`);
  assert.equal(cardActivity(prepared.columns.paused[0]),'Ready to start');
  assert.equal(cardActivity({column:'running',summary:{activity:'Running tests'}}),'Running tests');
  assert.equal(cardActivity({column:'done',summary:{completion_status:'failed'}}),'Run failed');
}

// Held state and reason come from the server, independent of local policy guesses.
const idle = sessions.map(x => ({...x, working: false, pending_interactions: 0}));
const heldQueue = [{id:8, text:'first', queued_at_ms:10, state:'held', reason:'server_restarted'},
  {id:9, text:'second', queued_at_ms:20, state:'queued'}];
const held = boardColumns(idle, heldQueue, {}, {now, level:'yolo'}).columns.running;
assert.deepEqual(held.map(c => [c.summary.id, c.held]), [[8,true],[9,false]]);
assert.equal(held[0].reason,'server_restarted');
assert.equal(isHeld({state:'queued', autonomy:'ask'}),false);
assert.equal(isHeld({state:'held'}),true);

// Card details: the activity line, the model label and today's totals.
{
  const { cardActivity, modelLabel, todayLine, todayUsage } = await import(`${dir}/mission.js`);
  const card = (column, summary, extra = {}) => ({ column, summary: s(9, summary), queued: false, held: false, brief: '', ...extra });
  assert.equal(cardActivity(card('needs', { pending_interactions: 2 })), '', 'the header already carries the request count');
  assert.equal(cardActivity(card('paused', { goal_state: 'paused' })), 'paused by you');
  assert.equal(cardActivity(card('paused', { goal_state: 'budget-limited' })), 'budget-limited');
  assert.equal(cardActivity(card('running', { working: true })), '▸ working');
  assert.equal(cardActivity(card('running', {}, { queued: true })), 'queued · starts when a slot frees');
  assert.equal(cardActivity(card('done', { goal_state: 'complete' })), '✓ goal complete');
  assert.equal(cardActivity(card('done', { worktree: { id: 1, state: 'ready' } })), '');
  assert.equal(cardActivity(card('done', { worktree: { id: 1 }, completion_status: 'failed' })), 'Run failed');
  assert.equal(cardActivity(card('done', {})), '');

  assert.equal(modelLabel('mimo-coding-plan/mimo-v2.5'), 'mimo-v2.5');
  assert.equal(modelLabel('gpt-5.5'), 'gpt-5.5');
  assert.equal(modelLabel(null), '');

  const noon = new Date(2026, 11, 7, 12).getTime();
  const today = todayUsage([s(1, { updated_at_ms: noon - 60_000, cost_micros: 410000 }), s(2, { updated_at_ms: noon - 1000, cost_micros: null }), s(3, { updated_at_ms: noon - 86_400_000 })], noon);
  assert.deepEqual(today, { agents: 2, cost_micros: 410000, unpriced: 1 });
  assert.deepEqual(todayUsage([s(2, { updated_at_ms: noon, cost_micros: null })], noon), { agents: 1, cost_micros: null, unpriced: 1 });
  assert.equal(todayLine(today), 'today $0.41 · no known price for 1 chat');
  assert.equal(todayLine({ cost_micros: 0, unpriced: 3 }), 'today $0.00 · no known price for 3 chats');
  assert.equal(todayLine({ cost_micros: 410000, unpriced: 0 }), 'today $0.41');
  assert.equal(todayLine({ cost_micros: null, unpriced: 2 }), '', 'no sum to qualify');
}

// Every isolation choice is retained in the server payload.
{
  const {ISOLATIONS, holdReason} = await import(dir + '/mission.js');
  assert.deepEqual(ISOLATIONS.map(([value]) => value), ['auto','worktree','checkout']);
  assert.match(holdReason('server_restarted'), /restarted/);
  assert.match(holdReason('authorization_changed'), /Confirm again/);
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

// Review triage never hides a failure or duplicates an outstanding decision.
{
  const { missionSections } = await import(`${dir}/mission.js`);
  const work = [
    s(101, {worktree:{id:'ready'},completion_status:'completed'}),
    s(102, {worktree:{id:'failed'},completion_status:'failed'}),
    s(103, {worktree:{id:'working'},working:true,completion_status:'completed'}),
    s(104, {worktree:{id:'waiting'},pending_interactions:1,completion_status:'completed'}),
  ];
  const {columns} = boardColumns(work, [], {}, {now});
  for (const phone of [false,true]) {
    const sections = missionSections(columns, phone);
    assert.deepEqual(sections.find(section=>section.name==='review').cards.map(card=>card.summary.id),[101]);
    const visible = sections.flatMap(section=>section.cards.map(card=>card.summary.id));
    assert.equal(new Set(visible).size,visible.length);
    assert.ok(visible.includes(102));
    assert.ok(visible.includes(103));
    assert.ok(!visible.includes(104));
    assert.equal(columns.needs[0].summary.id,104);
  }
}

// Finishing a run does not establish passing or fresh verification evidence.
{
  const { cardVerification, cardActivity } = await import(`${dir}/mission.js`);
  const finished = { completion_status: 'completed' };
  const evidence = value => cardVerification({ ...finished, completion_verification: value });
  assert.equal(cardVerification({}), null);
  assert.equal(cardVerification({ ...finished, working: true }), null);
  assert.equal(evidence(null).label, 'No checks recorded');
  assert.equal(evidence({ status: 'passed', total: 0 }).label, 'No checks recorded');
  assert.equal(evidence({ status: 'passed', freshness: 'fresh', total: 2, passed: 2 }).label, 'Checks passed');
  assert.equal(evidence({ status: 'passed', freshness: 'stale', total: 2, passed: 2 }).label, 'Verification stale');
  assert.equal(evidence({ status: 'passed', total: 2, passed: 2 }).label, 'Partially verified');
  assert.equal(evidence({ status: 'failed', total: 2, passed: 1 }).label, 'Verification failed');
  assert.equal(evidence({ status: 'blocked' }).label, 'Verification blocked');
  const combined = checks => cardVerification({ ...finished, worktree: { combined: true, checks } }).label;
  assert.equal(combined({ status: 'passed', freshness: 'fresh', total: 1, passed: 1 }), 'Checks passed');
  assert.equal(combined(null), 'No checks recorded');
  assert.equal(evidence({ status: 'incomplete', total: 2, passed: 0 }).label, 'Checks not finished');
  assert.equal(cardActivity({ summary: finished, column: 'done' }), '');
  assert.equal(cardActivity({ summary: { ...finished, goal_state: 'complete' }, column: 'done' }), '✓ goal complete');
  assert.equal(cardActivity({ summary: { completion_status: 'failed' }, column: 'paused' }), 'Run failed');
  assert.equal(cardActivity({ summary: { completion_status: 'failed', completion_verification: { status: 'failed' } }, column: 'paused' }), 'Checks failed');
}

// Agents of other open projects join the view, and never by guesswork.
{
  const { peerSessions, projectSections, controlSections, matchesSession } = await import(`${dir}/mission.js`);
  const agent = (id, extra = {}) => ({ id, title: 'Agent ' + id, updated_at_ms: now - 1000, progress_done: 1, progress_total: 2, ...extra });
  const pear = { label: 'b', name: 'Pear', agents: [agent(1, { pending_interactions: 1, working: true }), agent(2, { queued: true }), agent(3, { checks_failed: true, checks_passed: 1, checks_total: 2 })] };
  const { sessions: peers, queue: waiting } = peerSessions([
    { label: 'a', name: 'Apple', current: true, agents: [agent(1)] },
    pear,
    { label: 'c', name: 'Grape', saved: true, agents: [agent(4, { working: true })] },
    { label: 'd', name: 'Plum', loading: true, agents: [agent(5)] },
  ], now);
  assert.deepEqual(peers.map(s => s.id), ['b:1', 'b:2', 'b:3'], 'only other open projects, under ids of their own');
  assert.deepEqual(peers.map(s => s.peer.id), [1, 2, 3]);
  assert.deepEqual(peers[0].todos, { completed: 1, total: 2, cancelled: undefined });
  assert.equal(peers[2].completion_verification.status, 'failed');
  assert.deepEqual(waiting.map(entry => entry.id), ['b:2']);
  assert.equal(peerSessions([{ ...pear, agents: [agent(9, { title: null })] }]).sessions[0].title, 'Session 9', 'an untitled chat shows its own number');
  assert.deepEqual(peerSessions(undefined), { sessions: [], queue: [] });

  const { columns } = boardColumns([s(1, { working: true }), ...peers], waiting, {}, { now });
  assert.deepEqual(columns.needs.map(card => card.summary.id), ['b:1']);
  const sections = [{ name: 'needs', cards: columns.needs }, { name: 'running', cards: columns.running }];
  assert.ok(matchesSession(peers[0], '', '#1'), 'search by the visible peer number');
  const board = controlSections(columns, false, true);
  assert.deepEqual(board.flatMap(section => section.cards.map(c => c.summary.id)), ['b:1', 1, 'b:2', 'b:3'],
    'peer requests stay on the board because the local decision lane cannot show them');
  const grouped = projectSections(sections, [{ label: 'a', name: 'Apple', current: true }, pear]);
  assert.deepEqual(grouped.map(section => section.cards.map(card => card.summary.id)), [[1], ['b:1', 'b:2']]);
}
