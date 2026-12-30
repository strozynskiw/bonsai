import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { CheckpointRecovery, canRewind, fileRewindReason, rewindReason, REWIND_MODES } = await import(`${dir}/rewind.js`);
const { Api, ApiError } = await import(`${dir}/api.js`);
const listing = (id, extra = {}) => ({ session_id: id, ready: true, reason: null, revision: `runtime-${id}:42`, checkpoints: [{ id: 8, prompt: '<script>user text</script>', code_state: 'check_on_restore' }], ...extra });
const receipt = (id, request) => ({ session_id: id, checkpoint_id: request.checkpoint_id, mode: request.mode, state: 'rewound' });
const deferred = () => { let resolve; const promise = new Promise(done => { resolve = done; }); return { promise, resolve }; };

function fixture() {
  const reads = [], writes = [], loads = [], restored = [];
  let serial = 0;
  const api = { checkpoints: async id => { reads.push(id); return listing(id); },
    rewind: async (id, request) => { writes.push([id, request]); return receipt(id, request); } };
  const flow = new CheckpointRecovery({ api: () => api, loadSession: async id => { loads.push(id); }, restored: (...args) => restored.push(args.filter(value => value !== undefined)), newId: () => `restore-${++serial}` });
  return { flow, api, reads, writes, loads, restored };
}

for (const mode of REWIND_MODES) {
  const f = fixture();
  await f.flow.load(4);
  assert.deepEqual(f.loads, [], 'browsing never loads a runtime');
  assert.equal(canRewind(f.flow.state(4)), false, 'explicit checkpoint selection is required');
  f.flow.choose(4, 8, mode.id);
  assert.equal(canRewind(f.flow.state(4)), true);
  await f.flow.submit(4);
  assert.deepEqual(f.writes[0], [4, { request_id: 'restore-1', checkpoint_id: 8, revision: 'runtime-4:42', mode: mode.id }]);
  assert.deepEqual(f.restored, [[4, mode.id]]);
  assert.equal(f.flow.blocked(4), false);
  await f.flow.submit(4);
  assert.equal(f.writes.length, 1, 'a completed dialog cannot submit again');
}

// Every ambiguous outcome keeps the exact receipt, even across a reopen/load.
for (const error of [new TypeError('connection lost'), new ApiError(503, 'unavailable'), new ApiError(200, 'api_version_mismatch')]) {
  const f = fixture();
  await f.flow.load(4); f.flow.choose(4, 8, 'both');
  let lose = true;
  f.api.rewind = async (id, request) => {
    f.writes.push([id, request]);
    if (lose) { lose = false; throw error; }
    return receipt(id, request);
  };
  await f.flow.submit(4);
  assert.equal(f.flow.state(4).phase, 'uncertain');
  assert.equal(f.flow.blocked(4), true);
  await f.flow.load(4, true);
  f.flow.choose(4, 99, 'conversation');
  assert.deepEqual(f.loads, []);
  assert.equal(f.reads.length, 1, 'uncertainty cannot create a fresh selection');
  await f.flow.submit(4);
  assert.deepEqual(f.writes[0], f.writes[1]);
  assert.equal(Object.isFrozen(f.writes[1][1]), true);
  assert.deepEqual(f.restored, [[4, 'both']]);
}

for (const code of ['checkpoint_changed', 'checkpoint_not_found', 'session_busy', 'workspace_untrusted', 'rewind_conflict', 'resume_required', 'scope_denied']) {
  const f = fixture();
  await f.flow.load(4); f.flow.choose(4, 8, 'code');
  const original = f.api.rewind;
  f.api.rewind = async () => { throw new ApiError(409, code); };
  await f.flow.submit(4);
  assert.equal(f.flow.state(4).phase, 'refused', code);
  assert.equal(f.flow.blocked(4), false, code);
  f.api.rewind = original;
  await f.flow.submit(4);
  assert.equal(f.writes.length, 0, 'a refusal cannot retry without reviewing a fresh listing');
  await f.flow.load(4);
  assert.equal(canRewind(f.flow.state(4)), false, 'refresh requires a new selection');
  f.flow.choose(4, 8, 'conversation'); await f.flow.submit(4);
  assert.equal(f.writes[0][1].request_id, 'restore-2');
  assert.notEqual(rewindReason(code), rewindReason('unknown'));
}

// A rejected receipt check cannot prove the original lost attempt did nothing.
for (const [status, code] of [[401, 'unauthorized'], [403, 'scope_denied'], [404, 'not_found'], [409, 'checkpoint_changed']]) {
  const f = fixture(); await f.flow.load(4); f.flow.choose(4, 8, 'both');
  let attempt = 0;
  f.api.rewind = async (id, request) => {
    f.writes.push([id, request]);
    if (++attempt === 1) throw new TypeError('response lost');
    if (attempt === 2) throw new ApiError(status, code);
    return receipt(id, request);
  };
  await f.flow.submit(4); await f.flow.submit(4);
  assert.equal(f.flow.state(4).phase, 'uncertain');
  assert.equal(f.flow.blocked(4), true, 'revoked access must not clear an unconfirmed restore');
  await f.flow.load(4); assert.equal(f.reads.length, 1);
  await f.flow.submit(4);
  assert.deepEqual(f.writes[0], f.writes[2]);
  assert.deepEqual(f.restored, [[4, 'both']]);
}

for (const code of ['recovery_required', 'interrupted_acceptance', 'request_conflict']) {
  const f = fixture();
  await f.flow.load(4); f.flow.choose(4, 8, 'both');
  f.api.rewind = async () => { throw new ApiError(409, code); };
  await f.flow.submit(4);
  assert.equal(f.flow.state(4).phase, 'recovery');
  assert.equal(f.flow.blocked(4), true);
  assert.match(f.flow.notice(4), /recover/);
  await f.flow.load(4); await f.flow.submit(4);
  assert.equal(f.reads.length, 1, 'a refresh cannot clear manual recovery');
}

const f = fixture();
const wait = deferred();
f.api.rewind = async (id, request) => { f.writes.push([id, request]); if (id === 4) await wait.promise; return receipt(id, request); };
await f.flow.load(4); f.flow.choose(4, 8, 'code');
const first = f.flow.submit(4);
await f.flow.submit(4);
assert.equal(f.writes.length, 1, 'double clicks do not create concurrent mutations');
await f.flow.load(5); f.flow.choose(5, 8, 'conversation'); await f.flow.submit(5);
assert.equal(f.flow.blocked(4), true);
assert.equal(f.flow.blocked(5), false);
wait.resolve(); await first;
assert.deepEqual(f.restored, [[5, 'conversation'], [4, 'code']], 'late completion stays with its own session');

// File eligibility is provisional, fail-closed, and independent of conversation.
for (const code_state of ['pending_journal', 'different_worktree', 'resume_required', 'future_unknown']) {
  const g = fixture(); g.api.checkpoints = async id => listing(id, { checkpoints: [{ id: 8, code_state }] });
  await g.flow.load(4);
  for (const mode of ['code', 'both']) { g.flow.choose(4, 8, mode); assert.equal(canRewind(g.flow.state(4)), false); }
  g.flow.choose(4, 8, 'conversation'); assert.equal(canRewind(g.flow.state(4)), true);
  assert.ok(fileRewindReason({ code_state }));
}
for (const extra of [{ ready: false, reason: 'session_busy' }, { ready: false, reason: 'resume_required', revision: null }, { checkpoints: [] }]) {
  const g = fixture(); g.api.checkpoints = async id => listing(id, extra);
  await g.flow.load(4); g.flow.choose(4, 8, 'both'); await g.flow.submit(4);
  assert.equal(g.writes.length, 0);
}
const g = fixture(); await g.flow.load(4, true); assert.deepEqual(g.loads, [4], 'load requires an explicit action');
for (const changed of [{ session_id: 99 }, { checkpoint_id: 99 }, { mode: 'code' }, { state: 'accepted' }]) {
  const bad = fixture(); await bad.flow.load(4); bad.flow.choose(4, 8, 'conversation');
  bad.api.rewind = async (id, request) => ({ ...receipt(id, request), ...changed });
  await bad.flow.submit(4);
  assert.equal(bad.flow.state(4).phase, 'uncertain', 'a mismatched receipt cannot confirm another restore');
  assert.equal(bad.restored.length, 0);
}
const old = deferred(); let reads = 0;
g.api.checkpoints = async id => ++reads === 1 ? old.promise : listing(id, { revision: 'newer' });
const stale = g.flow.load(4); await g.flow.load(4); old.resolve(listing(4)); await stale;
assert.equal(g.flow.state(4).listing.revision, 'newer', 'a delayed listing cannot replace a newer read');
g.api.checkpoints = async () => listing(99); await g.flow.load(4);
assert.equal(g.flow.state(4).phase, 'load_error', 'a foreign listing cannot be selected');

// Forking needs a conversation checkpoint, even if its file journal is unavailable.
{
  const f = fixture();
  f.api.checkpoints = async id => listing(id, { checkpoints: [{ id: 8, code_state: 'different_worktree' }] });
  await f.flow.load(4);
  f.flow.choose(4, 8, 'fork');
  assert.equal(canRewind(f.flow.state(4)), true);
  const calls = [];
  f.api.fork = async (id, request) => {
    calls.push(request);
    if (calls.length === 1) throw new Error('lost reply');
    return { state: 'forked', session_id: 7, parent_id: calls.length === 2 ? 99 : id, checkpoint_id: 8, prompt: 'Try it differently' };
  };
  await f.flow.submit(4);
  assert.equal(f.flow.state(4).phase, 'uncertain');
  await f.flow.submit(4);
  assert.equal(f.flow.state(4).phase, 'uncertain', 'a foreign receipt cannot open another session');
  await f.flow.submit(4);
  assert.equal(calls[0], calls[2]);
  assert.deepEqual(f.restored, [[4, 'fork', 7, 'Try it differently']]);
  assert.equal(f.writes.length, 0, 'fork never calls rewind');
}

const fetchBefore = globalThis.fetch;
try {
  const calls = [];
  globalThis.fetch = async (url, options) => {
    calls.push({ url, options });
    return new Response(JSON.stringify({ ok: true }), { headers: { 'Bonsai-API-Version': 'experimental-v0' } });
  };
  const api = new Api('test-only-token');
  await api.checkpoints(4);
  const request = { request_id: 'fixed-receipt', checkpoint_id: 8, revision: 'runtime:42', mode: 'both' };
  await api.rewind(4, request); await api.rewind(4, request);
  assert.equal(calls[0].url, '/api/experimental/v0/sessions/4/checkpoints');
  assert.equal(calls[0].options.method, 'GET');
  assert.equal(calls[1].options.body, calls[2].options.body);
  assert.equal(calls[1].url, '/api/experimental/v0/sessions/4/rewind');
  assert.ok(calls[1].options.signal instanceof AbortSignal, 'a lost response has a bounded wait, without cancelling the server mutation');
  await api.fork(4, { ...request, mode: 'fork' });
  assert.equal(calls[3].url, '/api/experimental/v0/sessions/4/fork');
  assert.deepEqual(JSON.parse(calls[3].options.body), { request_id: request.request_id, checkpoint_id: 8, revision: request.revision });
} finally { globalThis.fetch = fetchBefore; }
console.log('checkpoint selection, guarded modes, navigation, refusals and uncertain receipt recovery passed');

assert.match(rewindReason('workspace_untrusted'), /bonsai trust.*retry/i);
