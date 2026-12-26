// Choices about conflicts: what is sent, and what a refresh keeps.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { answers, carryOver, questions } = await import(`${dir}/conflicts.js`);

const same = { same: { start: '', left_out: 4, end: 'x\n' } };
const part = (project, agent) => ({ project, base: '', agent, masked: false });
const lines = { path: 'a.rs', kind: 'lines', parts: [same, part('1\n', '2\n'), same, part('3\n', '4\n')] };
const logo = { path: 'logo.png', kind: 'versions', project: [], agent: [{ path: 'logo.png', bytes: 9, text: null, masked: false }] };

assert.equal(questions(lines).length, 2, 'agreed lines are not a question');
assert.equal(questions(logo).length, 1, 'a file as a whole is one question');

// Every conflict is answered, and anything undecided stays open.
assert.deepEqual(answers([lines, logo], new Map()), { 'a.rs': ['open', 'open'], 'logo.png': ['open'] });
const made = new Map([['a.rs', [undefined, { text: '' }]], ['logo.png', ['agent']], ['gone.rs', ['project']]]);
assert.deepEqual(answers([lines, logo], made), { 'a.rs': ['open', { text: '' }], 'logo.png': ['agent'] });

// After the files changed, only choices about unchanged conflicts are kept.
const moved = { ...lines, parts: [same, part('1\n', '2\n'), same, part('3 changed\n', '4\n')] };
assert.deepEqual([...carryOver([lines, logo], [moved, logo], made).keys()], ['logo.png']);
assert.deepEqual([...carryOver([lines, logo], [lines], made).keys()], ['a.rs']);
console.log('conflicts ok');
