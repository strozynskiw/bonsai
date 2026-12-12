import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { stopRun } = await import(dir + '/console.js');
const { emptySession, applyEvent, applySnapshot } = await import(dir + '/store.js');
const { Api } = await import(dir + '/api.js');

const live = { state: 'running', run_id: 'r1' };
function setup(tool = 'write') {
  const calls = [], hints = [];
  const session = emptySession(4);
  applyEvent(session, { kind: 'lifecycle', ...live });
  applyEvent(session, { kind: 'tool_started', id: 'tool1', name: tool, arguments: '{}' });
  const state = { session, link: 'live', api: { interrupt: async (...args) => calls.push(args) } };
  const stop = (confirm = assert.fail, run) => stopRun(state, confirm, () => {}, msg => hints.push(msg), run);
  return { calls, hints, state, stop };
}

// Cancel, repeated shortcuts and a resync while confirming a write.
{
  const { calls, state, stop } = setup();
  await stop(async (title, body, ok) => {
    assert.equal(title, 'Stop this run?');
    assert.match(body, /won’t undo/);
    assert.equal(ok, 'Stop run');
    await stop();
    return false;
  });
  assert.equal(state.confirmStop, null);
  assert.equal(state.session.stopping, false);
  assert.deepEqual(calls, []);
  await stop(async () => {
    state.session = applySnapshot(state.session, live);
    return true;
  });
  await stop();
  assert.deepEqual(calls, [[4, 'r1']]);
  assert.equal(state.session.stopping, true);
  assert.equal(applySnapshot(state.session, live).stopping, true);
  assert.equal(applySnapshot(state.session, { ...live, run_id: 'r2' }).stopping, false);
  applyEvent(state.session, { kind: 'lifecycle', state: 'interrupted', run_id: 'r1' });
  assert.equal(state.session.stopping, false);
  await stop();
  assert.equal(calls.length, 1);
}

// A stale palette action or dialog must never cancel a later run.
for (const change of [
  state => { state.session = applySnapshot(emptySession(5), { ...live, run_id: 'r2' }); },
  state => applyEvent(state.session, { kind: 'lifecycle', ...live, run_id: 'r2' }),
  state => applyEvent(state.session, { kind: 'lifecycle', state: 'idle' }),
  state => { state.readOnly = true; },
  state => { state.link = 'reconnecting'; },
  state => { state.settings = true; },
  state => { state.library = true; },
]) {
  const { calls, state, stop } = setup('edit');
  await stop(assert.fail, 'old');
  await stop(async () => { change(state); return true; });
  await stop(assert.fail, 'r1');
  assert.equal(state.confirmStop, null);
  assert.equal(state.session.stopping, false);
  assert.deepEqual(calls, []);
}

// A running patch can also arrive in a snapshot. Failure permits retry.
{
  const { state, hints, stop } = setup();
  state.session = applySnapshot(state.session, { ...live, transcript: [
    { type: 'tool_activity', data: { id: 'patch', name: 'apply_patch', status: 'running' } },
  ] });
  let confirmations = 0;
  state.api.interrupt = async () => { throw { code: 'interrupt_conflict' }; };
  await stop(async () => { confirmations++; return true; });
  assert.equal(confirmations, 1);
  assert.deepEqual(hints, ['This run has ended.']);
  assert.equal(state.session.stopping, false);
  await stop(async () => { confirmations++; return false; });
  assert.equal(confirmations, 2);
}

// An earlier write must not trigger a warning during a later read.
{
  const { calls, state, stop } = setup();
  applyEvent(state.session, { kind: 'tool_result', id: 'tool1', result: { status: 'succeeded' } });
  applyEvent(state.session, { kind: 'tool_started', id: 'tool2', name: 'read', arguments: '{}' });
  await stop();
  assert.deepEqual(calls, [[4, 'r1']]);
}

// A late failure cannot clear the next run's pending cancellation.
{
  const { state, hints, stop } = setup('read');
  let reject;
  state.api.interrupt = () => new Promise((_, fail) => { reject = fail; });
  const pending = stop();
  assert.equal(state.session.stopping, true);
  await stop();
  applyEvent(state.session, { kind: 'lifecycle', ...live, run_id: 'r2' });
  assert.equal(state.session.stopping, false);
  state.api.interrupt = async () => {};
  await stop();
  assert.equal(state.session.stopping, true);
  reject(new Error('late'));
  await pending;
  assert.equal(state.session.stopping, true);
  assert.deepEqual(hints, []);
}

const api = new Api('test');
assert.throws(() => api.interrupt(4), /Missing run ID/);
globalThis.fetch = async (path, init) => {
  assert.equal(path, '/api/experimental/v0/sessions/4/interrupt');
  assert.equal(init.method, 'POST');
  const body = JSON.parse(init.body);
  assert.equal(body.run_id, 'r1');
  assert.ok(body.request_id);
  return Response.json({}, { headers: { 'bonsai-api-version': 'experimental-v0' } });
};
await api.interrupt(4, 'r1');
