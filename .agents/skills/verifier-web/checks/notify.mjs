import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { listAlerts, sessionAlerts, promptIndex, alertText, notificationKinds, readNotificationKinds, saveNotificationKind, Notifier } = await import(`${dir}/notify.js`);

const s = (id, extra = {}) => ({ id, updated_at_ms: 1, working: false, pending_interactions: 0, goal_state: null, ...extra });
const kinds = (alerts) => alerts.map((a) => [a.id, a.kind]);

// First load alerts nothing.
assert.deepEqual(listAlerts(null, [s(1, { pending_interactions: 1 })], null), []);
// New prompt on a listed session; a run ending; a goal run ending blocked.
const prev = [s(1, { working: true }), s(2, { working: true }), s(3, { working: true }), s(4)];
const next = [s(1, { working: true, pending_interactions: 1 }), s(2), s(3, { goal_state: 'blocked' }), s(4)];
assert.deepEqual(kinds(listAlerts(prev, next, null)), [[1, 'approval'], [2, 'done'], [3, 'failed']]);
// The open session is skipped: its stream reports sooner.
assert.deepEqual(kinds(listAlerts(prev, next, 1)), [[2, 'done'], [3, 'failed']]);
// Unchanged lists and new sessions alert nothing.
assert.deepEqual(listAlerts(next, next, null), []);
assert.deepEqual(listAlerts([], [s(9, { pending_interactions: 1 })], null), []);
// Stopping with a prompt open is the prompt, not "done".
assert.deepEqual(kinds(listAlerts([s(1, { working: true })], [s(1, { working: false, pending_interactions: 1 })], null)), [[1, 'approval']]);

// Open session: new request ids alert once, by kind; switching sessions alerts nothing.
const before = { id: 5, pending: ['a'], running: true };
const after = { id: 5, pending: [{ request_id: 'a', kind: 'permission' }, { request_id: 'b', kind: 'question' }], running: true, outcome: null };
assert.deepEqual(kinds(sessionAlerts(before, after)), [[5, 'question']]);
assert.deepEqual(sessionAlerts(null, after), []);
assert.deepEqual(sessionAlerts({ ...before, id: 4 }, after), []);
// Run ends: completed → done, anything else → failed; with prompts open, no end alert.
assert.deepEqual(kinds(sessionAlerts(before, { id: 5, pending: [], running: false, outcome: 'completed' })), [[5, 'done']]);
assert.deepEqual(kinds(sessionAlerts(before, { id: 5, pending: [], running: false, outcome: 'blocked' })), [[5, 'failed']]);
assert.deepEqual(kinds(sessionAlerts(before, { id: 5, pending: [], running: false, outcome: null })), [[5, 'done']]);
// Keys are unique per prompt so the notifier never repeats one.
assert.notEqual(listAlerts(prev, next, null)[0].key, listAlerts(next, [s(1, { working: true, pending_interactions: 2 })], null)[0].key);

// A quick background turn can begin and end between two idle list reads.
// Match the actual terminal report, even when persisted status lags behind.
const finished = (run_id, status = 'completed', extra = {}) => s(5, {
  loaded: true, last_finished: { run_id, status }, ...extra,
});
const firstRun = finished('first');
const secondRun = finished('second', 'completed', { completion_status: 'failed' });
const stoppedRun = finished('third', 'failed', { completion_status: 'completed' });
const fast = listAlerts([firstRun], [secondRun], null);
const stopped = listAlerts([secondRun], [stoppedRun], null);
assert.deepEqual(kinds(fast), [[5, 'done']]);
assert.deepEqual(kinds(stopped), [[5, 'failed']]);
assert.deepEqual(listAlerts(null, [firstRun], null), [], 'opening the page is quiet');
assert.deepEqual(kinds(listAlerts([], [firstRun], null)), [[5, 'done']], 'new background session');
assert.deepEqual(listAlerts([firstRun], [secondRun], 5), [], 'stream owns open session');
assert.deepEqual(listAlerts([firstRun], [{ ...firstRun, updated_at_ms: 99 }], null), []);
assert.deepEqual(listAlerts([{ ...firstRun, working: true }], [firstRun], null), [], 'same finish after child work');
assert.deepEqual(listAlerts([firstRun], [s(5, { loaded: false, last_finished: null })], null), []);
assert.deepEqual(listAlerts([firstRun], [finished('second', 'completed', {
  pending_interactions: 1, pending_requests: [],
})], null), [], 'do not announce completion over a waiting prompt');
assert.deepEqual(kinds(listAlerts([s(5, { working: true, loaded: false })], [
  s(5, { loaded: false, last_finished: null, completion_status: 'failed' }),
], null)), [[5, 'failed']], 'external session owners retain aggregate fallback');
const ended = (runId, outcome) => sessionAlerts({ ...before, runId },
  { id: 5, runId, running: false, pending: [], outcome });
assert.deepEqual(ended('second', 'completed'), fast, 'one key across stream and polling');
assert.deepEqual(ended('third', 'failed'), stopped);
assert.notEqual(ended('first', 'completed')[0].key, fast[0].key);

// The count can stay the same while one request replaces another.
const ref = (id, run = 'r1') => ({ run_id: run, request_id: id, kind: 'approval' });
const listed = (...refs) => [s(5, { pending_interactions: refs.length, pending_requests: refs })];
const replaced = listAlerts(listed(ref(1), ref(2)), listed(ref(1), ref(3)), null);
assert.equal(replaced.length, 1);
const target = { run_id: 'r1', request_id: 3 };
assert.deepEqual(replaced[0].target, target);
assert.deepEqual(listAlerts(listed(ref(1)), listed(ref(2)), 5), []);
assert.deepEqual(listAlerts(null, listed(ref(1)), null), []);
assert.deepEqual(kinds(listAlerts([], listed(ref(1)), null)), [[5, 'approval']]);
assert.equal(listAlerts(listed(ref(1)), listed(ref(1, 'r2')), null).length, 1);
const snapshot = { id: 5, runId: 'r1', running: true, pending: [ref(1), ref(3)] };
const live = sessionAlerts({ ...snapshot, pending: [1] }, snapshot);
assert.deepEqual(live, replaced, 'poll and SSE must deduplicate');
assert.equal(sessionAlerts({ ...snapshot, runId: 'r0', pending: [1, 3] }, snapshot).length, 2);
assert.equal(promptIndex(snapshot, target), 1);
assert.equal(promptIndex(snapshot, null), 0);
assert.equal(promptIndex(snapshot, ref(2)), -1, 'resolved request');
assert.equal(promptIndex(snapshot, ref(3, 'r0')), -1, 'different run');

// Titles and task details stay off the lock screen.
assert.equal(alertText({ id: 1, kind: 'approval' }), 'Session 1 needs your approval');
assert.equal(alertText({ id: 1, kind: 'failed' }), 'Session 1 stopped without finishing');
console.log('notify checks passed');

// Background agents distinguish questions, approvals and failed completions.
assert.deepEqual(kinds(listAlerts([s(1)], [s(1, { pending_interactions: 1, pending_questions: 1 })], null)), [[1, 'question']]);
assert.deepEqual(kinds(listAlerts([s(1)], [s(1, { pending_interactions: 2, pending_questions: 1 })], null)), [[1, 'question'], [1, 'approval']]);
assert.deepEqual(kinds(listAlerts([s(1, { pending_interactions: 1, pending_questions: 1 })], [s(1, { pending_interactions: 1 })], null)), [[1, 'approval']]);
assert.deepEqual(kinds(listAlerts([s(1, { working: true })], [s(1, { completion_status: 'failed' })], null)), [[1, 'failed']]);
assert.deepEqual(kinds(listAlerts([s(1, { working: true })], [s(1, { completion_status: 'interrupted' })], null)), [[1, 'failed']]);

// Existing opt-ins keep all events. Per-kind choices survive later changes
// and actually filter delivered notifications, not just the Settings display.
const values = new Map([['bonsai.notify', 'on']]);
const storage = { getItem: (key) => values.get(key) ?? null, setItem: (key, value) => values.set(key, value), removeItem: (key) => values.delete(key) };
assert.deepEqual(readNotificationKinds(storage), { approval: true, question: true, done: true, failed: true });
assert.deepEqual(notificationKinds({ approval: false, unknown: false }), { approval: false, question: true, done: true, failed: true });
saveNotificationKind('approval', false, storage);
saveNotificationKind('failed', false, storage);
assert.equal(readNotificationKinds(storage).approval, false);
assert.throws(() => saveNotificationKind('unknown', true, storage));
const saved = Object.fromEntries(['localStorage', 'Notification', 'document', 'window'].map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)]));
const delivered = [];
try {
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: storage });
  Object.defineProperty(globalThis, 'document', { configurable: true, value: { hidden: true } });
  Object.defineProperty(globalThis, 'Notification', { configurable: true, value: class {
    static permission = 'granted';
    constructor(title, options) { delivered.push({ title, ...options }); }
  } });
  const notifier = new Notifier({ title: () => assert.fail('browser alerts must not read titles'), open() {} });
  notifier.fire(['approval', 'question', 'done', 'failed'].map((kind, id) => ({ id, kind, key: kind })));
  assert.deepEqual(delivered.map((n) => n.body), ['Session 1 has a question for you', 'Session 2 finished']);
  notifier.fire([{ id: 1, kind: 'question', key: 'question' }]);
  assert.equal(delivered.length, 2, 'still deduplicates enabled events');
  const clicks = [];
  const banners = [];
  Object.defineProperty(globalThis, 'window', { configurable: true, value: { focus() {} } });
  Object.defineProperty(globalThis, 'Notification', { configurable: true, value: class {
    static permission = 'granted';
    constructor(title, options) { this.tag = options.tag; banners.push(this); }
    close() { this.closed = true; }
  } });
  saveNotificationKind('approval', true, storage);
  const links = new Notifier({ open: (...args) => clicks.push(args) });
  const delayed = links.beforeRefresh();
  links.fire(listAlerts([], listed(ref(1), ref(3)), null));
  links.fire(live);
  assert.equal(banners.length, 2);
  assert.notEqual(banners[0].tag, banners[1].tag);
  banners[1].onclick();
  assert.deepEqual(clicks, [[5, target]]);

  links.fire(fast);
  links.fire(ended('second', 'completed'));
  assert.equal(banners.length, 3, 'one browser banner for one run');
  banners.at(-1).onclick();
  assert.deepEqual(clicks.pop(), [5, undefined], 'completion opens chat without a prompt');
  links.fire(stopped);
  assert.equal(banners.length, 3, 'failed alerts are disabled');

  delayed([], null);
  assert.ok(!banners[0].closed, 'a stale list cannot close a newer alert');
  links.beforeRefresh()([], snapshot);
  assert.ok(!banners[0].closed, 'the live prompt wins over an older poll');
  links.reconcileLive({ ...snapshot, id: 8, pending: [] });
  assert.ok(!banners[0].closed, 'switching sessions cannot withdraw a request');
  links.reconcileLive({ ...snapshot, pending: [ref(3)] });
  assert.ok(banners[0].closed, 'the stream resolved this request');
  links.fire(listAlerts([], listed(ref(1, 'r2'), ref(2, 'r2')), null));
  links.beforeRefresh()(listed(ref(1, 'r3'), ref(2, 'r2')), null);
  assert.ok(banners[3].closed, 'a reused number in a new run is a different request');
  assert.ok(!banners[4].closed, 'the other request still needs an answer');
  links.setKind('approval', false);
  assert.ok(banners[4].closed);
  links.setKind('approval', true);
  links.fire(listAlerts([], listed(ref(1, 'r4'), ref(2, 'r4')), null));
  banners[5].onclose();
  await links.toggle();
  assert.ok(!banners[5].closed && banners[6].closed, 'dismiss only outstanding browser prompts');
  await links.toggle();
  assert.deepEqual(clicks, [[5, target]], 'withdrawal never opens a chat');

  document.hidden = false;
  const foreground = listAlerts([], listed(ref(5, 'foreground')), null);
  links.fire(foreground);
  document.hidden = true;
  links.fire(foreground);
  assert.equal(banners.length, 7, 'a delayed poll cannot replay an already visible prompt');
  links.fire(listAlerts([], listed(ref(5, 'background')), null));
  const last = banners.at(-1);
  links.beforeRefresh()([s(5, {pending_interactions:1})], null);
  assert.ok(!last.closed, 'a legacy server cannot identify the pending request by count');
  last.close = () => { throw new Error('unsupported'); };
  assert.doesNotThrow(() => links.beforeRefresh()([], null));

  // The explicit test works in a foreground tab and cannot answer a prompt.
  document.hidden = false;
  const preview = links.test();
  const test = banners.at(-1);
  assert.equal(test.tag, 'bonsai-test');
  assert.equal(test.onclick, undefined);
  test.onshow();
  await preview;
  const rejected = links.test();
  banners.at(-1).onerror();
  await assert.rejects(rejected, error => /Test alert failed/.test(error));
  const timeout = globalThis.setTimeout;
  try {
    let expire;
    globalThis.setTimeout = (callback, ms) => { assert.equal(ms, 8000); expire = callback; };
    const silent = links.test();
    expire();
    await assert.rejects(silent, error => /Test alert failed/.test(error));
  } finally { globalThis.setTimeout = timeout; }
  document.hidden = true;
  Object.defineProperty(globalThis, 'Notification', { configurable: true, value: class {
    static permission = 'granted';
    constructor() { throw new TypeError('webview does not support construction'); }
  } });
  assert.doesNotThrow(() => notifier.fire([{ id: 9, kind: 'done', key: 'unsupported' }]));
  await assert.rejects(notifier.test(), error => /Test alert failed/.test(error));
  await notifier.toggle();
  await assert.rejects(notifier.test(), error => /Turn on/.test(error));
  let grant, requests = 0;
  Object.defineProperty(globalThis, 'Notification', { configurable: true, value: class {
    static permission = 'default';
    static requestPermission() {
      requests++;
      return new Promise(resolve => { grant = resolve; });
    }
  } });
  await assert.rejects(notifier.test(), error => /Turn on/.test(error));
  assert.equal(requests, 0, 'test never prompts');
  const asking = notifier.toggle();
  assert.ok(notifier.busy);
  await notifier.toggle();
  assert.equal(requests, 1, 'no second permission prompt');
  grant('denied');
  assert.equal(await asking, false);
  assert.equal(notifier.busy, false);
  notifier.fire([{ id: 9, kind: 'done', key: 'off' }]);
  assert.equal(delivered.length, 2, 'master off still prevents every event');
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, get() { throw new Error('storage blocked'); } });
  assert.equal(notifier.enabled, false);
  assert.deepEqual(notifier.kinds, notificationKinds(null));
} finally {
  for (const [key, descriptor] of Object.entries(saved)) {
    if (descriptor) Object.defineProperty(globalThis, key, descriptor);
    else delete globalThis[key];
  }
}
console.log('notification preferences passed');

// Native windows remain distinct from browser opt-ins, even if a webview
// exposes a broken Notification API or denies localStorage access.
const previousDocument = Object.getOwnPropertyDescriptor(globalThis, 'document');
const page = { hidden: false, hasFocus: () => true };
const sent = [];
const opened = [];
const native = { prefs: { enabled: false, kinds: {} }, async send(event) { if (event.type === 'load') return this.prefs; sent.push(event); } };
try {
  Object.defineProperty(globalThis, 'document', { configurable: true, value: page });
  const shell = new Notifier({ title: () => assert.fail('native alerts must not contain titles'), open: (...args) => opened.push(args) }, native);
  await shell.ready;
  assert.equal(shell.supported, true);
  assert.equal(shell.blocked, false);
  await assert.rejects(shell.test(), error => /Turn on/.test(error));
  const event = { id: 7, kind: 'approval', key: 'secret-request' };
  shell.fire([event], true);
  assert.equal(sent.length, 0);
  assert.equal(await shell.toggle(), true);
  assert.equal(sent.pop().type, 'configure');
  await assert.rejects(shell.test(), error => /Update/.test(error));
  native.testAlert = true;
  await shell.test();
  assert.deepEqual(sent.pop(), { type: 'test' });
  assert.deepEqual(opened, []);
  const bridge = native.send;
  native.send = async () => { throw 'No notification service'; };
  await assert.rejects(shell.test(), error => error === 'No notification service');
  assert.equal(shell.enabled, true, 'a failed delivery does not modify the opt-in');
  native.send = bridge;
  await shell.setKind('question', false);
  assert.equal(sent.pop().prefs.kinds.question, false);
  shell.fire([event]);
  assert.equal(sent.length, 0, 'a visible open chat is quiet');
  shell.fire([event, { ...event, key: 'q', kind: 'question' }], true);
  shell.fire([event], true);
  assert.deepEqual(sent.splice(0), [{ type: 'alert', id: 7, kind: 'approval' }]);
  shell.fire(ended('first', 'completed'));
  shell.fire(listAlerts([], [firstRun], null), true);
  assert.equal(sent.length, 0, 'a visible finish stays quiet after changing chats');
  shell.fire(ended('second', 'completed'), true);
  shell.fire(fast, true);
  shell.fire(stopped, true);
  shell.fire(ended('third', 'failed'), true);
  assert.deepEqual(sent.splice(0), [
    { type: 'alert', id: 5, kind: 'done' },
    { type: 'alert', id: 5, kind: 'failed' },
  ], 'deduplicate native delivery in either order and omit run metadata');
  native.open(7);
  assert.deepEqual(opened, [[7]]);
  shell.fire(live, true);
  assert.deepEqual(sent.pop(), { type: 'alert', id: 5, kind: 'approval' }, 'legacy shell');
  native.promptTargets = true;
  const newer = listAlerts([], listed(ref(3, 'r2')), null);
  shell.fire(newer, true);
  assert.deepEqual(sent.pop(), { type: 'alert', id: 5, kind: 'approval', target: newer[0].target });
  native.open(5, newer[0].target);
  assert.deepEqual(opened.pop(), [5, newer[0].target]);
  page.hasFocus = () => false;
  shell.fire([{ ...event, key: 'b', kind: 'failed' }]);
  assert.deepEqual(sent.pop(), { type: 'alert', id: 7, kind: 'failed' });
  assert.equal(await shell.toggle(), false);
  sent.length = 0;
  const waiting = [s(7, { pending_interactions: 3 }), s(9, { pending_interactions: 2 })];
  shell.waiting(waiting, null);
  shell.waiting(waiting, null);
  shell.waiting(waiting, { id: 7, pending: [] });
  shell.waiting([], { id: 9, pending: [] });
  assert.deepEqual(sent.splice(0), [
    { type: 'waiting', count: 2, first: 7 },
    { type: 'waiting', count: 1, first: 9 },
    { type: 'waiting', count: 0, first: null },
  ]);
  native.send = async () => { throw new Error('denied'); };
  await assert.rejects(shell.toggle(), /denied/);
  assert.equal(shell.enabled, false);
  assert.equal(shell.busy, false, 'a permission failure must allow retry');

  // A retry and two quick edits must preserve both edits and the previous
  // choice, without dispatching a second permission request.
  native.send = async event => { sent.push(event); };
  const retry = shell.toggle();
  assert.equal(shell.busy, true);
  await shell.toggle();
  await retry;
  assert.equal(sent.length, 1);
  await Promise.all([shell.setKind('done', false), shell.setKind('failed', false)]);
  assert.deepEqual(sent.at(-1).prefs, {
    enabled: true, kinds: { approval: true, question: false, done: false, failed: false },
  });
} finally {
  if (previousDocument) Object.defineProperty(globalThis, 'document', previousDocument);
  else delete globalThis.document;
}
console.log('native notification checks passed');
