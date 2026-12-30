import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { collectChanges, composeMessage, selectReviewPath, reviewExchanges, reviewRequests } = await import(`${dir}/review.js`);
const { completedReviewTurns, uniqueReviewRequests } = await import(`${dir}/view.js`);

const diff = (path, added) => ({ path, added_lines: added, removed_lines: 1, hunks: [] });
const items = [
  { kind: 'tool', key: 't-1', diff: { ...diff('a.py', 2), additional_files: [diff('b.py', 1)] } },
  { kind: 'assistant', key: 'a-2' },
  { kind: 'tool', key: 't-3', diff: diff('a.py', 3) },
];
const files = collectChanges(items);
assert.deepEqual([...files.keys()], ['a.py', 'b.py']);
assert.equal(files.get('a.py').added, null, 'cannot compose edits without their lines');
assert.deepEqual(files.get('a.py').edits.map((e) => e.key), ['t-1:0', 't-3:0']);
assert.equal(files.get('b.py').edits[0].key, 't-1:1');
assert.equal(selectReviewPath(new Map(), 'b.py', true), 'b.py', 'keep the linked file while its preview loads');
assert.equal(selectReviewPath(files, 'missing.py', true), 'missing.py', 'a missing linked file must not silently open another file');
assert.equal(selectReviewPath(files, 'b.py', true), 'b.py');
assert.equal(selectReviewPath(files, null, false), 'a.py');
assert.equal(selectReviewPath(files, 'missing.py', false), 'a.py');

const text = composeMessage([
  { path: 'calc.py', line: 2, code: '  return a + b', text: 'Why not sum()?', intent: 'ask' },
  { path: 'calc.py', line: null, code: '', text: 'Add a docstring\nwith an example', intent: 'fix' },
]);
assert.match(text, /1\. Ask — calc\.py:2\n {3}Line: `return a \+ b`\n {3}Comment: Why not sum\(\)\?/);
assert.match(text, /2\. Fix — calc\.py\n {3}Comment: Add a docstring\n {3}with an example/);
console.log('review checks passed');
{
  const { Api } = await import(`${dir}/api.js`);
  const previous = globalThis.fetch;
  const requests = [];
  try {
    globalThis.fetch = async (url, options) => {
      requests.push({url, body: JSON.parse(options.body)});
      if (requests.length === 1 || requests.length === 4) throw new TypeError('response lost');
      return new Response('{"state":"accepted"}', { headers: { 'Bonsai-API-Version': 'experimental-v0' } });
    };
    const api = new Api('synthetic-token');
    const questions = [{location:'x:4-6 (old)', code:'@file', text:'Why?'}];
    await assert.rejects(api.askReview(8, questions));
    await api.askReview(8, questions);
    assert.deepEqual(requests[0], requests[1]);
    assert.equal(requests[1].url, '/api/experimental/v0/sessions/8/review/questions');
    assert.deepEqual(requests[1].body.questions, questions);
    await api.askReview(8, questions);
    assert.notEqual(requests[1].body.request_id, requests[2].body.request_id);
    const comments = [{path:'calc.py',range:'2',intent:'fix',text:'Simplify return',code:'    result = a + b'},
      {path:'test.py',range:'',intent:'ask',text:'What is covered?',code:''}];
    await assert.rejects(api.fixReview(8, comments));
    await api.fixReview(8, comments);
    assert.deepEqual(requests[3], requests[4]);
    assert.equal(requests[4].url, '/api/experimental/v0/sessions/8/review/fixes');
    assert.deepEqual(requests[4].body.comments, comments);
    const batch = comments.map((c,i) => ({...c,line:i ? null : 2, scoped:true}));
    assert.equal(composeMessage(batch), 'Review fixes for ["calc.py"]\n\n1. Fix — calc.py:2\nSimplify return\n    result = a + b\n\n2. Ask — test.py\nWhat is covered?\n');
  } finally { globalThis.fetch = previous; }
}
{
  const fix = { id:'fix', state:'sent', batch:'both', path:'a.py', intent:'fix', line:1, code:'a', text:'Simplify' };
  const ask = { ...fix, id:'ask', intent:'ask', text:'Why?' };
  const batch = [fix, ask];
  const index = reviewRequests(batch);
  const start = { key:'u', kind:'user', text:composeMessage(batch) };
  const answer = { kind:'assistant', text:'Done with **both**.' };
  const report = { status:'completed', verification:{status:'passed', checks:[{status:'passed'}]}, verification_evidence:{freshness:'fresh'} };
  const end = {kind:'completion', report};
  const exchange = (...items) => reviewExchanges(items, index);
  const history = [start, ...items, answer, end, {kind:'user', text:'next'}, {...end}];
  const completed = completedReviewTurns(history, uniqueReviewRequests(history, index));
  assert.equal(completed.size, 1);
  assert.equal(completed.get(end).reply, answer.text);
  assert.equal(completed.get(end).edits.get('a.py').length, 2);
  const full = exchange(start, ...items, answer, end, {kind:'user',text:'next'}, {kind:'assistant', text:'later'}, end);
  assert.deepEqual(full.get('fix').edits.map(e => e.key), ['t-1:0', 't-3:0']);
  assert.equal(full.get('fix').verification.label, 'Verified');
  assert.equal(full.get('ask').shared, true);
  assert.equal(full.get('ask').reply, answer.text);
  assert.equal(full.get('ask').edits, undefined, 'Ask never claims an edit in a shared response');
  assert.equal(full.get('fix').newer, false, 'multiple edits within the reply do not date it');
  const later = {kind:'tool',key:'later',diff:{...diff('sub/a.py',2),additional_files:[diff('a.py',1)]}};
  const dated = exchange(start, items[0], answer, end, {kind:'user',text:'Continue'}, later);
  assert.equal(dated.get('fix').newer, true);
  assert.equal(dated.get('ask').newer, true);
  assert.deepEqual(dated.get('fix').edits.map(e => e.key), ['t-1:0'], 'the original evidence stays scoped to the reply');
  assert.equal(exchange(start, answer, end, {...later,diff:diff('sub/a.py',1)}).get('ask').newer, false);
  const again = {...fix,id:'again',batch:'again',text:'One more pass'};
  const sessions = reviewExchanges([start,items[0],end,
    {kind:'user',text:composeMessage([again])},later,{...end}], reviewRequests([...batch,again]));
  assert.equal(sessions.get('fix').newer, true);
  assert.equal(sessions.get('again').newer, false);
  assert.equal(exchange(start, items[0], end).get('fix').edits[0].file.path, 'a.py');
  assert.equal(exchange(start, {kind:'tool', diff:diff('other.py', 1)}, end, ...items).get('fix').edits, undefined);
  assert.equal(exchange(start, answer, items[0], end).get('fix').reply, null, 'progress before a tool is not a final reply');
  for (const boundary of [{kind:'user',text:'next'}, {kind:'error'}, {kind:'retried'}]) {
    assert.deepEqual(exchange(start, boundary, answer, end).get('fix'), { key:'u' });
  }
  assert.deepEqual(exchange(start, answer).get('fix'), {key:'u'}, 'no partial reply');
  for (const [status, outcome] of [['interrupted','stopped'],['failed','failed'],['blocked','blocked'],
    ['unverified','unverified'],['budget_exhausted','budget reached']]) {
    const report = {kind:'completion',key:'end',report:{status}};
    const failed = exchange(start, items[0], answer, {kind:'error'}, report);
    for (const c of batch) assert.deepEqual(failed.get(c.id), {key:'u',outcome,resultKey:'end'},
      'an incomplete run points at the report without claiming any answer or fix');
    assert.deepEqual(exchange(start, {kind:'user',text:'other'}, report).get('ask'), {key:'u'});
    assert.deepEqual(exchange({...start,requestId:'queued'}, report).get('ask'), {key:'u'});
    assert.equal(exchange(start, report, start, report).size, 0);
  }
  assert.deepEqual(exchange({...start, queued:'delivered'}, answer, end).get('fix'), {key:'u'});
  assert.equal(exchange(start, answer, end, start, answer, end).size, 0, 'ambiguous requests have no links');
  assert.equal(exchange({...start,images:['image']}, answer, end).size, 0);
  assert.equal(exchange(start, answer, end).get('fix').edits, undefined);
  assert.equal(exchange(start, {kind:'assistant',text:'a'.repeat(10000)}, end).get('fix').reply.length, 1201);
}
{
  const one = [{ id: 'x', path: 'src/a.rs', line: 3, code: 'let a = 1;', text: 'rename', intent: 'fix', state: 'draft' }];
  const own = composeMessage(one);
  const handed = composeMessage(one, { id: 7, title: 'calc review' });
  if (!own.startsWith('Review comments on the changes in this session')) throw new Error('own header');
  if (!handed.startsWith('Review comments on changes another agent made in session 7 (calc review)')) throw new Error('handoff header');
  if (!handed.includes('src/a.rs:3')) throw new Error('handoff body');
  console.log('handoff ok');
}

// Worktree preview (BACKLOG #2): the files and the landing buttons' state.
{
  const { previewChanges, landingState } = await import(`${dir}/review.js`);
  const preview = (status, conflicts = []) => ({
    merge: { status, conflicts },
    files: [{ path: 'tracked.txt', added_lines: 1, removed_lines: 1, hunks: [] }, { path: 'new.txt', added_lines: 2, removed_lines: 0, hunks: [] }],
    omitted: [],
  });
  const files = previewChanges(preview('clean'));
  assert.deepEqual([...files.keys()], ['tracked.txt', 'new.txt']);
  assert.equal(files.get('new.txt').added, 2);
  assert.equal(files.get('tracked.txt').edits[0].key, 'worktree:tracked.txt');
  assert.equal(previewChanges(null).size, 0);

  const idle = { idle: true, busy: false };
  const clean = landingState({ preview: preview('clean'), error: '' }, idle);
  assert.equal(clean.merge.disabled, false);
  assert.equal(clean.status.tone, 'ok');
  assert.deepEqual(clean.conflicts, []);
  assert.equal(landingState({ preview: preview('three_way'), error: '' }, idle).merge.disabled, false);

  // Conflicts: Merge off and the files named; Keep and Discard still work.
  const conflicted = landingState({ preview: preview('conflicts', ['tracked.txt']), error: '' }, idle);
  assert.equal(conflicted.merge.disabled, true);
  assert.deepEqual(conflicted.conflicts, ['tracked.txt']);
  assert.match(conflicted.status.text, /Conflicts with the checkout in 1 file$/);
  assert.equal(conflicted.status.tone, 'warn');
  assert.equal(conflicted.keep.disabled, false);
  assert.equal(conflicted.discard.disabled, false);

  assert.equal(conflicted.resolve.disabled, false);
  assert.ok(!clean.resolve, 'nothing to resolve');
  assert.equal(landingState({ preview: preview('conflicts', ['tracked.txt']), error: '' }, { idle: false, busy: false }).resolve.disabled, true);
  // Markers left in a file: the agent finishes it before anything merges.
  const open = landingState({ preview: preview('open', ['tracked.txt']), error: '' }, idle);
  assert.deepEqual([open.merge.disabled, open.resolve, open.conflicts], [true, false, ['tracked.txt']]);

  // No preview yet, or it failed: Merge waits; the others do not.
  const loading = landingState({ preview: null, error: '' }, idle);
  assert.equal(loading.merge.disabled, true);
  assert.equal(loading.keep.disabled, false);
  assert.match(landingState({ preview: null, error: 'worktree_failed' }, idle).status.text, /worktree_failed/);

  // While the agent works or a landing runs, nothing lands.
  for (const state of [{ idle: false, busy: false }, { idle: true, busy: true }]) {
    const blocked = landingState({ preview: preview('clean'), error: '' }, state);
    assert.ok(blocked.merge.disabled && blocked.keep.disabled && blocked.discard.disabled);
  }
  console.log('worktree landing ok');
}

// Word highlights never change the source or split Unicode code points.
const { changedSpan } = await import(`${dir}/review.js`);
assert.deepEqual(changedSpan('now >= deadline', 'now > deadline'), ['now ', '>=', ' deadline']);
assert.deepEqual(changedSpan('now > deadline', 'now >= deadline'), ['now ', '>', ' deadline']);
assert.equal(changedSpan('same', 'same'), null);
assert.equal(changedSpan('unrelated', 'different'), null);
const unicode = changedSpan('name = "🌳";', 'name = "🌱";');
assert.equal(unicode.join(''), 'name = "🌳";');
assert.equal(unicode[1], '🌳');
