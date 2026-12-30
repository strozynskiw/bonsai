import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { createSpawn } = await import(`${dir}/spawn.js`);
const { createLanding } = await import(`${dir}/landing.js`);

function fixture() {
  const calls = [];
  const record = (name) => (...args) => { calls.push([name, ...args]); };
  const state = {
    sessions: [], session: { id: 1 }, queue: [], agentLimit: 1,
    api: {
      createSession: async () => ({ session_id: ++lastId }),
      releaseStart: record('release'), cancelStart: record('cancel'),
      landWorktree: async () => ({ message: 'Merged' }),
    },
  };
  let lastId = 1;
  const chat = {
    select: async (id, opts) => { state.session = { id }; calls.push(['select', id, opts]); },
    detachStream: (id) => { calls.push(['detach', id]); return true; },
    stream: record('stream'), notice: record('notice'),
  };
  const hooks = {
    state, chat, confirmInPage: async () => false, setConn: record('status'),
    refreshSessions: async () => { calls.push(['refresh']); },
  };
  return {
    calls, state,
    ...createSpawn({ ...hooks, select: chat.select, openPlan: record('plan'), refreshModels: record('models') }),
    ...createLanding(hooks),
  };
}

// Reject a known text-only first message before creating a persisted session.
// A corrected choice admits the same local images exactly once.
{
  const { state, spawn } = fixture();
  const created = [], starts = [];
  state.models = {default:{provider_id:'mock',model:'text'},groups:[{
    provider_id:'mock',models:['text','vision'], capabilities:{
      text:{supports_images:false}, vision:{supports_images:true},
    },
  }]};
  state.api.createSession = async selection => {
    created.push(selection.model);
    return {session_id:2};
  };
  state.api.queueStart = async (id, _, images) => {
    if (created.at(-1) === 'text') throw Object.assign(new Error('Choose a vision model'), {code:'image_model_unsupported'});
    starts.push([id,images.map(image => image.key)]);
    return {id};
  };
  const images = [{key:'local-image',name:'fixture.png',data:'AAAA',mimeType:'image/png'}];
  for (const selection of [null, {provider_id:'mock',model:'text'}])
    await assert.rejects(spawn('Describe', false, selection, 'auto', 'code', 'ask', images), {code:'image_model_unsupported'});
  assert.deepEqual(created, [], 'a rejected image must not leave an empty chat');
  assert.deepEqual(starts, []);
  assert.equal(images.length, 1);
  await spawn('Describe', false, {provider_id:'mock',model:'vision'}, 'auto', 'code', 'ask', images);
  assert.deepEqual(created, ['vision']);
  assert.deepEqual(starts, [[2,['local-image']]]);
}

// A size override is saved during session creation, before the queue reply.
{
  const { calls, state, spawn } = fixture();
  const ids = [];
  state.api.queueStart = async id => {
    ids.push(id);
    if (ids.length === 1) throw new Error('offline');
    return {id};
  };
  const selection = {provider_id:'mock', model:'model', context_size:32000};
  await assert.rejects(spawn('draft', false, selection), /offline/);
  assert.equal(selection.context_size, undefined);
  await spawn('draft', false, selection);
  assert.deepEqual(ids, [2, 2], 'retry reuses the configured session');
  assert.equal(calls.filter(([kind]) => kind === 'models').length, 1);
}

// An uncertain first image may be retried, but changing it starts a new intent.
{
  const {state, spawn} = fixture();
  const ids = [];
  state.api.queueStart = async (id, _, images) => {
    ids.push([id, images[0].key]);
    if (ids.length < 3) throw new Error('offline');
    return {id};
  };
  const submit = key => spawn('', false, null, 'auto', 'code', 'ask', [{key}]);
  await assert.rejects(submit('before'), /offline/);
  await assert.rejects(submit('before'), /offline/);
  await submit('after');
  assert.deepEqual(ids, [[2,'before'],[2,'before'],[3,'after']]);
}

// A deliberate change after losing the response is a different submission.
for (const change of [{context_size:64000}, {model:'other'}, {text:'new goal'}]) {
  const { state, spawn } = fixture();
  const ids = [];
  state.api.queueStart = async id => {
    ids.push(id);
    if (ids.length === 1) throw new Error('offline');
    return {id};
  };
  const selection = {provider_id:'mock', model:'model', context_size:32000};
  await assert.rejects(spawn('draft', false, selection), /offline/);
  const {text, ...settings} = change;
  await spawn(text ?? 'draft', false, {...selection, ...settings});
  assert.deepEqual(ids, [2, 3]);
}

// A lost queue reply must reuse the created session on retry.
{
  const { calls, state, spawn } = fixture();
  const starts = [];
  state.api.queueStart = async (id, options) => {
    starts.push([id, options]);
    if (starts.length === 1) throw new Error('offline');
    return {id};
  };
  const plan = () => spawn('draft', false, null, 'worktree', 'plan', 'balanced');
  await assert.rejects(plan(), /offline/);
  assert.deepEqual(calls.splice(0), [['refresh']], 'look for the accepted task before suggesting a retry');
  await plan();
  const request = [2, { text: 'draft', goal: false, mode: 'planning', isolation: 'worktree', max_autonomy: 'balanced' }];
  assert.deepEqual(starts, [request, request]);
  assert.deepEqual(calls, [['select', 2, {starting:true}], ['refresh'], ['plan']]);

  // A new agent behind a busy agent must leave the current session alone.
  state.sessions = [{ id: 2, working: true }];
  calls.length = 0;
  await plan();
  assert.equal(starts.at(-1)[0], 3);
  assert.deepEqual(calls, [['refresh']]);
}

// Cancelling confirmation must leave the queue, stream and worktree intact.
{
  const { calls, state, spawn, queueAction, landWorktree } = fixture();
  state.sessions = [{ id: 1, autonomy: 'yolo' }];
  state.queue = [{ id: 1, queue_id: 14 }];
  assert.equal(await spawn('draft', false, null, 'auto', 'code', 'yolo'), false);
  await queueAction(1, true);
  await landWorktree(1, 'discard');
  assert.deepEqual(calls, []);
  state.sessions[0].autonomy = 'ask';
  await queueAction(1, true);
  await queueAction(1, false);
  assert.deepEqual(calls, [['release', 1, 14, 'ask'], ['refresh'], ['cancel', 1, 14], ['refresh']]);
}

// Successful landing reloads the session. A failed merge resumes the same stream.
{
  const { calls, state, landWorktree } = fixture();
  await landWorktree(1, 'merge');
  assert.deepEqual(calls, [
    ['detach', 1], ['status', ''], ['notice', 'Merged'], ['refresh'], ['select', 1, { live: true }],
  ]);
  calls.length = 0;
  state.api.landWorktree = async () => { throw new Error('conflict'); };
  await landWorktree(1, 'merge');
  assert.deepEqual(calls.map(([name]) => name), ['detach', 'status', 'refresh', 'stream']);
  assert.match(calls[1][1], /conflict/);
}

// A commit unloads the session even when Git refuses it, and the reason reaches the form.
{
  const { calls, state, commitWorktree } = fixture();
  state.api.commit = async () => ({ commit: 'c0ffee' });
  assert.deepEqual(await commitWorktree(1, {}), { commit: 'c0ffee' });
  assert.deepEqual(calls.map(([name]) => name), ['detach', 'refresh', 'select']);
  calls.length = 0;
  state.api.commit = async () => { throw new Error('hook'); };
  await assert.rejects(commitWorktree(1, {}), /hook/);
  assert.deepEqual(calls.map(([name]) => name), ['detach', 'refresh', 'select']);
}

// Switching sessions while the merge is in flight must win over reattachment.
{
  const { calls, state, landWorktree } = fixture();
  const landing = landWorktree(1, 'merge');
  state.session = { id: 2 };
  await landing;
  assert.deepEqual(calls.map(([name]) => name), ['detach', 'status', 'notice', 'refresh']);
}
