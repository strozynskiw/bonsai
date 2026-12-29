import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { retryTarget, canRetryRun, RETRY_MESSAGE } = await import(`${dir}/chat.js`);
const { emptySession, applyEvent, applySnapshot, prependTranscript, hasRuntime } = await import(`${dir}/store.js`);
const { Api } = await import(`${dir}/api.js`);

// A second client can resume and finish between two session list polls.
const stored = {loaded: false, working: false, pending_interactions: 0};
assert.equal(hasRuntime(stored), false, 'keep untouched chats in storage');
assert.equal(hasRuntime({...stored, loaded: true}), true, 'follow a newly idle runtime');
assert.equal(hasRuntime({...stored, working: true}), true);
assert.equal(hasRuntime({...stored, pending_interactions: 1}), true);

const s = emptySession(4);
applyEvent(s, { kind: 'lifecycle', state: 'running', run_id: 'failed-run' });
applyEvent(s, { kind: 'user_message', text: 'Fix the calculation' });
applyEvent(s, { kind: 'error', code: 'execution_failed', message: 'Execution failed; inspect local diagnostics' });
assert.equal(retryTarget(s), null, 'the error is not terminal until lifecycle confirms it');
applyEvent(s, { kind: 'completion', report: { status: 'failed' } });
applyEvent(s, { kind: 'lifecycle', state: 'idle', run_id: 'failed-run' });
const target = retryTarget(s);
assert.equal(target.key, s.items[1].key);
assert.equal(target.runId, 'failed-run');
// Passing undefined as the force parameter of classList.toggle would
// alternate the two-line limit on every render of a failed turn.
assert.equal(target.interrupted, false);
assert.equal(s.items[1].code, 'execution_failed');
assert.equal(canRetryRun({ target }), true);
for (const state of ['running', 'readOnly', 'offline', 'sending', 'stopping', 'accepted']) {
  assert.equal(canRetryRun({ target, [state]: true }), false, state);
}
assert.equal(canRetryRun({ target, pending: 1 }), false);
assert.equal(canRetryRun({ target: null }), false);
prependTranscript(s, [{ type: 'user_message', data: { text: 'Older request' } }], 0);
assert.equal(retryTarget(s).token, target.token, 'paging does not create a new logical recovery');
applyEvent(s, { kind: 'user_message', text: 'A new request' });
assert.equal(retryTarget(s), null, 'never retry an older error after a new request');

const transcript = [
  { type: 'user_message', data: { text: 'Fix the calculation' } },
  { type: 'error', data: { error: { title: 'execution_failed', detail: 'Execution failed; inspect local diagnostics' } } },
  { type: 'completion_report', data: { status: 'failed' } },
];
const archived = applySnapshot(emptySession(4), { state: 'unloaded', transcript });
assert.equal(retryTarget(archived).runId, null);
assert.equal(archived.items[1].kind, 'error');
const recovered = applySnapshot(emptySession(4), { state: 'idle', transcript: [...transcript, { type: 'completion_report', data: { status: 'completed' } }] });
assert.equal(retryTarget(recovered), null, 'a successful completion supersedes an earlier failure');
for (const status of ['interrupted', 'blocked', 'budget_exhausted', 'unverified']) {
  const stopped = applySnapshot(emptySession(4), { state: 'idle', transcript: [...transcript.slice(0, 2), { type: 'completion_report', data: { status } }] });
  if (status === 'interrupted') {
    assert.equal(retryTarget(stopped).summary, 'Fix the calculation');
    assert.equal(retryTarget(stopped).interrupted, true);
    // Files and task counts already have their own controls. Surface
    // the next step even when the original request spans several lines.
    stopped.items.at(-1).report.changed_files = [{path:'example.rs'}];
    stopped.todos = [{status:'completed',content:'Update the file'}, {status:'pending',content:'Run the tests'}];
    const retry = retryTarget(stopped);
    assert.equal(retry.summary, 'Next · Run the tests');
    stopped.todos = [];
    assert.equal(retryTarget(stopped).summary, 'Fix the calculation');
    assert.equal(retryTarget(stopped).token, retry.token);
    const first = 'a'.repeat(99);
    const last = first + '🌱';
    const prompt = stopped.items.findLast(item => item.kind === 'user');
    const original = prompt.text;
    prompt.text = last;
    assert.equal(retryTarget(stopped).summary, last);
    prompt.text += ' more';
    assert.equal(retryTarget(stopped).summary, first + '…');
    stopped.todos = [{status:'pending',content:prompt.text}];
    assert.equal(retryTarget(stopped).summary, 'Next · ' + first + '…');
    prompt.text = original;
  } else assert.equal(retryTarget(stopped), null, status);
}
const noRequest = applySnapshot(emptySession(4), { state: 'failed', transcript: [] });
assert.equal(retryTarget(noRequest), null, 'startup failure has no request to continue');
const undelivered = applySnapshot(emptySession(4), { state: 'unloaded', transcript: [
  { type: 'queued_user_message', data: { text: 'Steering not delivered', delivery: 'interrupted' } }, ...transcript.slice(1),
] });
assert.equal(retryTarget(undelivered), null, 'do not silently substitute an undelivered follow-up for the request');
const failed = applySnapshot(emptySession(4), { state: 'failed', failure: 'execution_failed', transcript: transcript.slice(0, 1) });
assert.equal(retryTarget(failed), null, 'a controller/persistence failure requires local recovery');
assert.equal(failed.items.at(-1).kind, 'error');
applyEvent(failed, { kind: 'lifecycle', state: 'failed' });
assert.equal(failed.items.filter(item => item.kind === 'error').length, 1, 'lifecycle fallback cannot duplicate a published error');
const legacy = applySnapshot(emptySession(4), { transcript: [{ type: 'command_output', data: { kind: 'error', text: 'Execution failed' } }] });
assert.equal(legacy.items[0].kind, 'error');

const requests = [];
globalThis.fetch = async (url, options) => {
  requests.push({ url, body: JSON.parse(options.body) });
  if (requests.length === 1) throw new TypeError('Response lost');
  return new Response(JSON.stringify({ run_id: 'next-run', state: 'accepted' }), { headers: { 'bonsai-api-version': 'experimental-v0' } });
};
const api = new Api('test-only-token');
await assert.rejects(api.retry(4, RETRY_MESSAGE, 'same-request', target.runId));
await api.retry(4, RETRY_MESSAGE, 'same-request', target.runId);
assert.deepEqual(requests[0], requests[1], 'an uncertain HTTP response uses the same receipt and run fence');
assert.equal(requests[0].body.retry.after_run_id, 'failed-run');
assert.equal(requests[0].body.request_id, 'same-request');
assert.match(RETRY_MESSAGE, /completed work/);
console.log('failed-turn recovery, admission and receipt checks passed');
const reportOnly = applySnapshot(emptySession(4), {state:'idle', transcript:[transcript[0], transcript[2]],
  todos:[{status:'in_progress',content:'Verify `fixes`'}]});
reportOnly.items.at(-1).report.caveats = ['Open tasks prevented completion.'];
assert.equal(retryTarget(reportOnly).summary, 'Retry continues from the current workspace · Next · Verify fixes');
archived.items[1].text = '429 rate limit';
assert.match(retryTarget(archived).summary, /Rate limited/);
assert.equal(retryTarget(reportOnly).key,undefined);

// Failing project checks are a result, not a broken run to retry.
reportOnly.items.at(-1).report.verification = { status: 'failed', checks: [] };
assert.equal(retryTarget(reportOnly), null);

// Only a generic retry can share the pending review controls. Retain
// instructions and specific error feedback in the dedicated recovery row.
{
  const report = {kind:'completion',report:{status:'failed',changed_files:[]}};
  const request = {kind:'user',text:'Retry me'};
  const session = {state:'idle',items:[request,report]};
  assert.equal(retryTarget(session).generic,true);
  assert.equal(retryTarget({...session,todos:[{status:'pending',content:'Check types'}]}).generic,false);
  assert.equal(retryTarget({...session,items:[request,{kind:'error',key:'rate',text:'429'},report]}).generic,false);
}

// A later attempt failed before its transcript could be saved. Retry or
// Resume would send the older request, and the notice expires on admission.
for (const state of ['unloaded', 'idle']) {
  for (const status of ['failed', 'interrupted', 'completed']) {
    const saved = [...transcript.slice(0, 2), { type: 'completion_report', data: { status } }];
    const notice = { type: 'command_output', data: { kind: 'status', text: 'Unsaved result' } };
    const restored = applySnapshot(emptySession(4), { state, unsaved_result: true, transcript: [...saved, notice] });
    assert.equal(retryTarget(restored), null, 'the last saved request predates the unsaved attempt');
    assert.equal(restored.items.at(-1).text, notice.data.text);
    applyEvent(restored, { kind: 'user_message', text: 'Next task' });
    applyEvent(restored, { kind: 'lifecycle', state: 'running', run_id: 'next' });
    applyEvent(restored, { kind: 'completion', report: { status: 'completed' } });
    applyEvent(restored, { kind: 'lifecycle', state: 'idle', run_id: 'next' });
    assert.deepEqual(restored.items.map(i => i.kind), ['user', 'error', 'completion', 'user', 'completion']);
    assert.equal(restored.items[2].report.status, status);
    assert.equal(restored.items[3].text, 'Next task');
    const ordinary = applySnapshot(emptySession(4), { state, transcript: [...saved, notice] });
    assert.equal(!!retryTarget(ordinary), status !== 'completed', 'ordinary notices leave recovery alone');
    applyEvent(ordinary, { kind: 'lifecycle', state: 'running', run_id: 'next' });
    assert.equal(ordinary.items.at(-1).text, notice.data.text);
  }
}

// An ordinary completed request may contain a very large paste. It
// doesn't need a recovery token, even when the session is refreshed.
assert.equal(retryTarget({items: [
  {kind: 'user', get text() { throw new Error('unexpected recovery token'); }},
  {kind: 'completion', report: {status: 'completed'}},
]}), null);
