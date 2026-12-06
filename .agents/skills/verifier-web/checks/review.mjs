import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { collectChanges, composeMessage } = await import(`${dir}/review.js`);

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
