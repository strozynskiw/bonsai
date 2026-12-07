import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { emptySession, applyEvent } = await import(`${dir}/store.js`);

// The live sink emits replacement previews, including its rolling head/tail.
const live = emptySession(4);
applyEvent(live, { kind: 'tool_started', id: 'terminal', name: 'bash', arguments: '{}' });
applyEvent(live, { kind: 'tool_output', id: 'terminal', text: 'one\n' });
applyEvent(live, { kind: 'tool_output', id: 'terminal', text: 'one\ntwo\n' });
assert.equal(live.items[0].output, 'one\ntwo\n');
const version = live.items[0].version;
applyEvent(live, { kind: 'tool_output', id: 'terminal', text: 'one\ntwo\n' });
assert.equal(live.items[0].version, version, 'unchanged output is not an unread update');
applyEvent(live, { kind: 'tool_output', id: 'terminal', text: 'a'.repeat(70 * 1024) });
assert.equal(live.items[0].output.length, 64 * 1024);
applyEvent(live, { kind: 'tool_output', id: 'terminal', text: 'head\n[middle omitted]\nnew tail\n' });
assert.equal(live.items[0].output, 'head\n[middle omitted]\nnew tail\n', 'the tail still updates after the size cap');
applyEvent(live, { kind: 'tool_output', id: 'missing', text: 'unmatched' });
assert.equal(live.items.length, 1);
console.log('replacement tool output checks passed');
