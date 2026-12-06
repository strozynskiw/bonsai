import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { emptySession, applySnapshot, prependTranscript, applyEvent } = await import(`${dir}/store.js`);

const user = (text) => ({ type: 'user_message', data: { text } });

// A long session arrives as its newest entries, with where they start.
const tail = applySnapshot(emptySession(7), { state: 'idle', offset: 250, total: 252, transcript: [user('new 1'), user('new 2')] });
assert.equal(tail.offset, 250);
assert.deepEqual(tail.items.map((i) => i.text), ['new 1', 'new 2']);

// Older pages go in front, in order, with keys that never collide.
prependTranscript(tail, [user('old 1'), user('old 2')], 248);
assert.equal(tail.offset, 248);
assert.deepEqual(tail.items.map((i) => i.text), ['old 1', 'old 2', 'new 1', 'new 2']);
assert.equal(new Set(tail.items.map((i) => i.key)).size, 4);

// Live events still append after paging.
applyEvent(tail, { kind: 'user_message', text: 'live' });
assert.equal(tail.items.at(-1).text, 'live');
assert.equal(new Set(tail.items.map((i) => i.key)).size, 5);

// A short session starts at the beginning: nothing earlier to show.
assert.equal(applySnapshot(emptySession(8), { transcript: [user('only')] }).offset, 0);

console.log('paging checks passed');
