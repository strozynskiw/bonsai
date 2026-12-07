import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { collectChanges, composeMessage, selectReviewPath } = await import(`${dir}/review.js`);

const diff = (path, added) => ({ path, added_lines: added, removed_lines: 1, hunks: [] });
const items = [
  { kind: 'tool', key: 't-1', diff: { ...diff('a.py', 2), additional_files: [diff('b.py', 1)] } },
  { kind: 'assistant', key: 'a-2' },
  { kind: 'tool', key: 't-3', diff: diff('a.py', 3) },
];
const files = collectChanges(items);
assert.deepEqual([...files.keys()], ['a.py', 'b.py']);
assert.equal(files.get('a.py').added, 5);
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
