import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { readEvents } = await import(`${dir}/sse.js`);

/** Parses `chunks` (strings, sent one network read each) into events. */
async function parse(chunks) {
  const bytes = chunks.map((c) => new TextEncoder().encode(c));
  const body = new ReadableStream({
    pull(controller) {
      if (bytes.length) controller.enqueue(bytes.shift());
      else controller.close();
    },
  });
  const out = [];
  for await (const ev of readEvents(body)) out.push(ev);
  return out;
}

// Fields, comments, multi-line data, the default event name.
assert.deepEqual(await parse([': hi\nevent: snapshot\nid: 3\ndata: {"a":1}\n\ndata: x\ndata: y\n\n']), [
  { event: 'snapshot', id: '3', data: '{"a":1}' },
  { event: 'message', id: null, data: 'x\ny' },
]);

// CRLF split across reads, and a bare CR line ending.
assert.deepEqual(await parse(['data: a\r', '\n\r', '\ndata: b\r\r']), [
  { event: 'message', id: null, data: 'a' },
  { event: 'message', id: null, data: 'b' },
]);

// A line split mid-way, and a burst of many events in one read.
assert.deepEqual(await parse(['da', 'ta: sp', 'lit\n', '\n']), [{ event: 'message', id: null, data: 'split' }]);
const burst = Array.from({ length: 5000 }, (_, i) => `event: event\nid: ${i}\ndata: {"kind":"assistant_delta","text":"${i}"}\n\n`).join('');
const started = performance.now();
const many = await parse([burst]);
assert.equal(many.length, 5000);
assert.equal(many[4999].id, '4999');
assert.ok(performance.now() - started < 1000, 'a 5,000-event read parses in linear time');

// A large single data line arriving in many small reads.
const big = 'x'.repeat(1 << 20);
const pieces = [];
for (let i = 0; i < big.length; i += 4096) pieces.push(big.slice(i, i + 4096));
const [snap] = await parse(['data: ', ...pieces, '\n\n']);
assert.equal(snap.data.length, big.length);

// A discarded attempt can move the page boundary. The console then
// reconnects without a cursor while the old response is still streaming.
const { applyEvent, applySnapshot, emptySession } = await import(`${dir}/store.js`);
const session = applySnapshot(emptySession(7), {
  state: 'running', run_id: 'r', offset: 3, attempt_start: 1,
  transcript: [{ type: 'assistant_message', data: { text: 'partial' } }],
});
let cancelled = 0;
const body = new ReadableStream({
  start(controller) {
    controller.enqueue(new TextEncoder().encode('event: event\nid: 4\ndata: {"kind":"attempt_discarded"}\n\n'));
  },
  cancel() { cancelled++; },
});
for await (const event of readEvents(body)) {
  applyEvent(session, JSON.parse(event.data));
  if (session.needsSnapshot) break;
}
assert.equal(session.needsSnapshot, true);
await new Promise(setImmediate); // Let the decoder propagate cancellation upstream.
assert.equal(cancelled, 1, 'reconnecting must cancel the old response body');
assert.equal(body.locked, false);
