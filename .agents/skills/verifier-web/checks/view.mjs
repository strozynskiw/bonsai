import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { summarizeReads, answeredLine } = await import(`${dir}/view.js`);
const { verificationSummary } = await import(`${dir}/view.js`);
assert.equal(verificationSummary(null).label,'No checks recorded');
assert.equal(verificationSummary({status:'passed',freshness:'fresh',passed:2,total:2}).label,'Verified');
assert.equal(verificationSummary({status:'passed',passed:2,total:2}).label,'Partially verified');
assert.equal(verificationSummary({status:'passed',freshness:'stale',passed:2,total:2}).label,'Verification stale');
assert.equal(verificationSummary({status:'passed',freshness:'fresh',passed:0,total:0}).label,'No checks recorded');
assert.equal(verificationSummary({status:'unstable',freshness:'fresh',passed:1,total:2}).label,'Partially verified');
assert.equal(verificationSummary({status:'failed',freshness:'blocked',passed:1,total:2}).label,'Verification failed');
assert.equal(verificationSummary({status:'blocked',passed:0,total:2}).label,'Verification blocked');
const unconfirmed = verificationSummary({status:'blocked', freshness:'blocked', passed:1, total:1});
assert.equal(unconfirmed.label, 'Final files unverified');
assert.equal(unconfirmed.tone, 'attention');
assert.equal(verificationSummary({status:'blocked',passed:1,total:2}).label,'Verification blocked');
const { emptySession, applyEvent, recordAnswer } = await import(`${dir}/store.js`);

const t = (name, status = 'succeeded') => ({ kind: 'tool', name, status });
assert.equal(summarizeReads([t('read'), t('read'), t('grep'), t('glob')]), 'Read 2 files, searched 2 patterns');
assert.equal(summarizeReads([t('grep'), t('read', 'running')]), 'Searching 1 pattern, reading 1 file…');
assert.equal(summarizeReads([t('symbol_search'), t('symbol_search')]), 'Searched 2 symbol queries');

const at = new Date(2026, 11, 6, 12, 4);
const perm = { kind: 'permission', request_id: 7, command: 'cargo test -p auth', decisions: ['allow_once', 'deny'] };
assert.match(answeredLine(perm, { kind: 'permission', decision: 'allow_once' }, at), /^Allowed once · 12:04( PM)? · cargo test -p auth$/);
const q = { kind: 'question', request_id: 8, header: 'Pick', options: [{ label: 'A' }, { label: 'B' }] };
assert.match(answeredLine(q, { kind: 'question', choices: [1] }, at), /^Answered B · 12:04( PM)?$/);
assert.match(answeredLine({ ...q, options: [] }, { kind: 'question', text: 'main' }, at), /^Answered “main” · 12:04( PM)?$/);

// Stop closes pending prompts without a decision. A real reply racing
// with Stop must retain its receipt whichever response arrives first.
for (const answerFirst of [true, false]) {
  const s = emptySession(1);
  for (const request of [perm, q]) applyEvent(s, { kind: 'interaction', request });
  s.stopping = true;
  const reply = () => recordAnswer(s, 7, 'Denied · 12:04', 'deny');
  if (answerFirst) reply();
  for (const request_id of [7, 8]) applyEvent(s, { kind:'interaction_resolved', request_id });
  assert.equal(s.pending.length, 0);
  assert.equal(s.items.length, Number(answerFirst), 'Stop is not an answer');
  if (!answerFirst) reply();
  assert.deepEqual(s.items.map(x => [x.text, x.decision]), [['Denied · 12:04', 'deny']]);
}

// Resolution before and after the HTTP answer both end in one line.
for (const order of ['event-first', 'answer-first']) {
  const s = emptySession(1);
  applyEvent(s, { kind: 'interaction', request: perm });
  const steps = [
    () => applyEvent(s, { kind: 'interaction_resolved', request_id: 7 }),
    () => recordAnswer(s, 7, 'Allowed once · 12:04'),
  ];
  if (order === 'answer-first') steps.reverse();
  steps.forEach((f) => f());
  const lines = s.items.filter((i) => i.kind === 'answered');
  assert.equal(lines.length, 1, order);
  assert.equal(lines[0].text, 'Allowed once · 12:04', order);
  assert.equal(s.pending.length, 0);
}
console.log('view checks passed');

// Command previews and metadata are checked on actual cards in console.mjs.
const { commandDuration } = await import(`${dir}/view.js`);
const span = (start, ms) => ({started_at_ms:start, duration_ms:ms});
for (const [ms, label] of [[0,'0 ms'], [42,'42 ms'], [1150,'1.2 s'], [1250,'1.3 s'],
                           [62_500,'1m 2s'], [3_661_000,'1h 1m 1s']]) {
  assert.equal(commandDuration([span(0,ms)]), label);
}
// Approval gaps do not count. Overlapping workers count once, even out of order.
assert.equal(commandDuration([span(2400,200),span(0,300),span(100,300),span(140,12)]), '600 ms');
assert.equal(commandDuration([]), null);
for (const timing of [null, {}, {started_at_ms:1000}, {started_at_ms:1000,finished_at_ms:1400},
  {legacy_duration_ms:42}, span(0,-1), span(0,'250'), span(0,Infinity), span(-1,40),
  span(0.5,50), span(Number.MAX_SAFE_INTEGER,1)]) {
  assert.equal(commandDuration([timing]), null, JSON.stringify(timing));
  assert.equal(commandDuration([span(0,45),timing]), null, 'no partial totals');
}

const { formatCost } = await import(`${dir}/view.js`);
assert.equal(formatCost(-1), '');
assert.equal(formatCost(null), '');
assert.equal(formatCost(0), '$0.00');
for (const micros of [1, 1900, 5000, 9999]) assert.equal(formatCost(micros), '<$0.01');
assert.equal(formatCost(10000), '$0.01');
assert.equal(formatCost(410000), '$0.41');

{
  const { waitNotice, combinedNotice } = await import(`${dir}/view.js`);
  // The end of a long reply can hide its first line on a short screen.
  const check = { status: 'passed', freshness: 'fresh', passed: 1, total: 1 };
  assert.deepEqual(combinedNotice(check), { text: 'Combined · 1 of 1 passed. Changes not applied.', combined: true });
  assert.equal(combinedNotice({...check, status:'failed', passed:0}).text, 'Verification failed. Changes not applied.');
  assert.equal(combinedNotice({...check, freshness:'stale'}).text, 'Verification stale. Changes not applied.');
  assert.equal(combinedNotice(null).text, 'No checks recorded. Changes not applied.');
  // Only a session waiting for the checkout may move; full slots just wait.
  assert.equal(waitNotice('slot_busy').canMove, true);
  assert.match(waitNotice('slot_busy').text, /worktree/);
  assert.equal(waitNotice('agents_busy').canMove, false);
  assert.equal(waitNotice(null).canMove, false);
  console.log('wait notice ok');
}

// The subject of a title change is the title, not a blank row.
{
  const { summarizeArgs } = await import(`${dir}/view.js`);
  const row = (name, args) => summarizeArgs({ kind: 'tool', name, args: JSON.stringify(args) });
  assert.equal(row('set_session_title', { title: 'Fix dates' }), 'Fix dates');
  assert.equal(row('plan_replace_draft', { title: 'Calendar', sections: [] }), 'Calendar');
  assert.equal(row('agent', { agent: 'explore', prompt: 'Look' }), 'explore');
  assert.equal(row('agent', { tasks: [{ id: 'left' }, { id: 'right' }] }), '2 tasks: left, right');
  assert.equal(row('mcp__docs__page', { title: 'Fix dates' }), '', 'other tools keep their own arguments');
}
