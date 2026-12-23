// The context meter and the live answer that replaces itself.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { tokens, share, ContextSizes } = await import(`${dir}/context.js`);
const { applyEvent, applySnapshot, emptySession } = await import(`${dir}/store.js`);

assert.deepEqual([undefined, 0, 999, 1000, 1240, 48_600, 999_999, 1_250_000].map(tokens), ['0', '0', '999', '1k', '1.2k', '49k', '1000k', '1.3M']);
assert.deepEqual([[0, 100], [1, 1000], [500, 1000], [2000, 1000], [5, 0]].map(([used, limit]) => share({ used, limit })), [0, 1, 50, 100, 0]);

const kept = new Map();
const storage = { getItem: key => kept.get(key) ?? null, setItem: (key, value) => kept.set(key, value) };
const sizes = new ContextSizes(storage);
sizes.set(7, { used: 10, limit: 100 });
assert.deepEqual(new ContextSizes(storage).get(7), { used: 10, limit: 100 }, 'survives a reload');
assert.equal(sizes.get(8), null);
for (let id = 100; id < 320; id++) sizes.set(id, { used: 1, limit: 2 });
assert.equal(sizes.get(7), null, 'old chats make room');
assert.equal(new ContextSizes({ getItem: () => '{', setItem() {} }).get(7), null);
assert.doesNotThrow(() => new ContextSizes({ getItem: () => null, setItem() { throw new Error('full'); } }).set(1, { used: 1, limit: 2 }));

// Drafted text shows at once. The checked answer takes its place on the same
// row, so nothing jumps, and a withdrawn draft leaves nothing behind.
const session = applySnapshot(emptySession(1), { state: 'running', run_id: 'r1', transcript: [], draft: 'Hel',
  usage: { context_tokens: 5, context_limit: 10 } });
assert.deepEqual(session.context, { used: 5, limit: 10 });
const send = (type, text) => applyEvent(session, { kind: type, text });
assert.equal(session.draft.text, 'Hel', 'a reconnect keeps the text on screen');
const row = session.draft;
send('assistant_draft', 'lo');
assert.equal(session.draft.text, 'Hello');
send('assistant_delta', 'Hello.');
assert.equal(session.draft, null);
assert.equal(session.items.length, 1);
assert.equal(session.items.at(-1), row, 'the same row carries the final text');
assert.equal(row.text, 'Hello.');
send('assistant_draft', 'and then');
send('assistant_draft_withdrawn');
assert.equal(session.draft, null);
assert.ok(!session.items.some(item => item.text === 'and then'));
console.log('context checks passed');
