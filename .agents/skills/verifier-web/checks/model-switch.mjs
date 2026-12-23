import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { changeModel } = await import(dir + '/console.js');
const { emptySession, applyEvent } = await import(dir + '/store.js');

const old = { provider_id: 'a', model: 'one' };
const next = { provider_id: 'b', model: 'two' };
function setup(setModel = async () => {}) {
  const log = [];
  const session = emptySession(4);
  const stream = {};
  const state = {
    session, stream, readOnly: false, switchingModel: null, sessions: [{ id: 4, ...old, model_choice: 'one' }, { id: 5, ...old }],
    api: { setModel: async (...args) => { log.push(['set', ...args]); return setModel(state); } },
  };
  const ui = {
    refresh: async () => { log.push(['refresh']); },
    select: async id => { log.push(['select', id]); },
    ensureLive: async () => { log.push(['live']); return true; },
    detachStream: () => { log.push(['detach']); state.stream = null; return true; },
    reopen: id => { log.push(['reopen', id]); },
    schedule: () => {}, hint: text => log.push(['hint', text]), blocked: () => false,
  };
  return { log, state, ui, session, stream, steps: () => log.map(([step]) => step) };
}

// A switch shows the choice at once and leaves the chat and stream alone.
{
  let during;
  const t = setup(async state => { during = state.switchingModel; });
  await changeModel(t.state, t.ui, next);
  assert.deepEqual(during, { id: 4, selection: next });
  assert.deepEqual(t.steps(), ['set', 'refresh', 'live', 'hint']);
  assert.equal(t.state.session, t.session);
  assert.equal(t.state.stream, t.stream);
  assert.equal(t.state.switchingModel, null);
  assert.deepEqual(t.state.sessions.map(row => row.model), ['two', 'one']);
}

// The chat is not read again, so the answer updates what it may send.
for (const answer of [true, false, null]) {
  const t = setup(async () => ({ supports_images: answer }));
  t.session.supportsImages = !answer;
  await changeModel(t.state, t.ui, next);
  assert.equal(t.session.supportsImages, answer);
}

// A failed list refresh is not a failed switch.
{
  const t = setup();
  t.ui.refresh = async () => { throw new Error('offline'); };
  await changeModel(t.state, t.ui, next);
  assert.deepEqual(t.log.at(-1), ['hint', 'Now on two']);
}

// A refusal puts the saved model back and says why.
{
  const t = setup(async () => { throw Object.assign(new Error('no'), { code: 'session_busy' }); });
  await changeModel(t.state, t.ui, next);
  assert.equal(t.state.switchingModel, null);
  assert.equal(t.state.sessions[0].model, 'one');
  assert.deepEqual(t.log.at(-1), ['hint', 'Model not changed: Wait for the run to finish']);
  assert.ok(!t.steps().includes('reopen'));
}

// New credentials rebuild the session: detach, reattach, or recover.
{
  const t = setup();
  await changeModel(t.state, t.ui, old, true);
  assert.deepEqual(t.steps(), ['detach', 'set', 'refresh', 'select', 'hint']);
  const failed = setup(async () => { throw new Error('gone'); });
  await changeModel(failed.state, failed.ui, old, true);
  assert.deepEqual(failed.steps(), ['detach', 'set', 'reopen', 'hint']);
}

// Leaving the chat, a running turn and a second click never touch it.
{
  const left = setup(async state => { state.session = emptySession(5); });
  await changeModel(left.state, left.ui, next);
  assert.ok(!left.steps().includes('live') && !left.steps().includes('select'));
  const busy = setup();
  applyEvent(busy.session, { kind: 'lifecycle', state: 'running', run_id: 'r1' });
  await changeModel(busy.state, busy.ui, next);
  const twice = setup();
  twice.state.switchingModel = { id: 4, selection: old };
  await changeModel(twice.state, twice.ui, next);
  assert.deepEqual([busy.log, twice.log], [[], []]);
}
