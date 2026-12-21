import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { parseRoute, routePath, stepSession, stepPrompt, isPlainKey } = await import(`${dir}/route.js`);

assert.deepEqual(parseRoute('/'), { session: null, review: false, plan: false });
assert.deepEqual(parseRoute('/new'), { session: null, review: false, plan: false, fresh: true });
assert.deepEqual(parseRoute('/s/592'), { session: 592, review: false, plan: false });
assert.deepEqual(parseRoute('/s/592/review'), { session: 592, review: true, plan: false });
for (const bad of ['/s/', '/s/0', '/s/01', '/s/x', '/s/1/', '/s/1/reviews', '/ui/app.js', '/s/12345678901234567']) {
  assert.deepEqual(parseRoute(bad), { session: null, review: false, plan: false }, bad);
}
for (const route of [{ session: null, review: false, plan: false }, { session: 7, review: false, plan: false }, { session: 7, review: true, plan: false }]) {
  assert.deepEqual(parseRoute(routePath(route)), route);
}
assert.equal(routePath({ session: null, review: true, plan: false }), '/');
// The plan canvas (BACKLOG #15).
assert.deepEqual(parseRoute('/s/7/plan'), { session: 7, review: false, plan: true });
assert.equal(routePath({ session: 7, review: false, plan: true }), '/s/7/plan');
assert.deepEqual(parseRoute('/s/7/plans'), { session: null, review: false, plan: false });

const ids = [5, 3, 9];
assert.equal(stepSession(ids, 3, 1), 9);
assert.equal(stepSession(ids, 3, -1), 5);
assert.equal(stepSession(ids, 9, 1), 9);
assert.equal(stepSession(ids, 5, -1), 5);
assert.equal(stepSession(ids, null, 1), 5);
assert.equal(stepSession(ids, null, -1), 9);
assert.equal(stepSession(ids, 42, 1), 5);
assert.equal(stepSession([], 1, 1), null);

assert.equal(stepPrompt(0, -1, 1), -1);
assert.equal(stepPrompt(3, -1, 1), 0);
assert.equal(stepPrompt(3, -1, -1), 2);
assert.equal(stepPrompt(3, 2, 1), 0);
assert.equal(stepPrompt(3, 0, -1), 2);

const target = (match) => ({ closest: (sel) => (match && sel.includes(match) ? {} : null) });
assert.equal(isPlainKey({ key: 'j', target: target(null) }), true);
assert.equal(isPlainKey({ key: 'j', metaKey: true, target: target(null) }), false);
assert.equal(isPlainKey({ key: 'j', target: target('textarea') }), false);
assert.equal(isPlainKey({ key: 'j', target: target('dialog[open]') }), false);
assert.equal(isPlainKey({ key: 'j', target: null }), true);
assert.equal(isPlainKey({ key: ']', isComposing: true }), false);
assert.equal(isPlainKey({ key: '[', defaultPrevented: true }), false);
console.log('route checks passed');
