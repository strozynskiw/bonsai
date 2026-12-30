import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
class Element {
  constructor(tag) { this.tag = tag; this.children = []; this.className = ''; this.listeners = {}; }
  append(...nodes) { this.children.push(...nodes); }
  addEventListener(name, run) { this.listeners[name] = run; }
  setAttribute() {}
  click() { return this.listeners.click?.({ currentTarget: this, preventDefault() {} }); }
}
globalThis.document = { createElement: tag => new Element(tag) };
const { canRunChecks, checkButtons, checkOffer, checksError, fixMessage, latestResult } = await import(`${dir}/checks.js`);
const { Api, ApiError } = await import(`${dir}/api.js`);

// A plain answer has nothing to check, and a verified result needs nothing.
const file = { path: 'a.rs' };
assert.equal(checkOffer(null), null);
assert.equal(checkOffer({ status: 'completed' }), null);
assert.deepEqual(checkOffer({ changed_files: [file] }), { kind: null, again: false, failed: [] });
const run = (status, checks, freshness = 'fresh') => ({ changed_files: [file],
  verification: { kind: 'build', status, checks }, verification_evidence: { freshness } });
assert.equal(checkOffer(run('passed', [{ status: 'passed' }])), null);
assert.equal(checkOffer(run('passed', [{ status: 'passed' }], 'stale')).again, true, 'later edits make a result old');
const failed = [{ command: 'make', status: 'failed', exit_code: 2 }, { command: 'make e2e', status: 'timed_out' }];
const offer = checkOffer({ ...run('failed', [{ command: 'lint', status: 'passed' }, ...failed]), changed_files: [] });
assert.equal(offer.kind, 'build', 'run the same lane again');
assert.deepEqual(offer.failed, failed);
assert.equal(fixMessage(offer.failed), 'Fix and rerun these checks\n• make (exit code 2)\n• make e2e (timed out)');
const command = 'echo "`date`" && make <input>';
assert.equal(fixMessage([{ command }]), 'Fix and rerun these checks\n• ' + command + ' (failed)');

// Only the newest result has buttons, and only while nothing follows it.
const old = { kind: 'completion' }, latest = { kind: 'completion' };
assert.equal(latestResult({ items: [old, { kind: 'user' }, latest] }), latest);
assert.equal(latestResult({ items: [old, { kind: 'user' }] }), null);
assert.equal(latestResult(null), null);
const session = { mode: 'coding', pending: [] };
assert.equal(canRunChecks(session), true);
for (const state of [{ readOnly: true }, { offline: true }, { busy: true }]) assert.equal(canRunChecks(session, state), false);
for (const change of [{ mode: 'planning' }, { pending: [{}] }, { goal: { state: 'active' } }]) {
  assert.equal(canRunChecks({ ...session, ...change }), false, JSON.stringify(change));
}

const calls = [];
const actions = { run: kind => calls.push(['run', kind]), fix: checks => calls.push(['fix', checks]) };
const first = checkButtons(checkOffer({ changed_files: [file] }), actions);
assert.deepEqual(first.children.map(b => b.textContent), ['Run checks']);
const again = checkButtons(offer, actions);
assert.deepEqual(again.children.map(b => b.textContent), ['Fix', 'Run again']);
for (const button of again.children) button.click();
assert.deepEqual(calls, [['fix', failed], ['run', 'build']]);

// A refusal is an answer: the next click is a new request. A lost response is not.
const requests = [];
const replies = [() => { throw new TypeError('lost'); }, () => [409, { error: { code: 'checks_unavailable' } }], () => [202, { run_id: 'r' }]];
globalThis.fetch = async (url, options) => {
  requests.push({ url: String(url), body: JSON.parse(options.body) });
  const [status, body] = replies.shift()();
  return new Response(JSON.stringify(body), { status, headers: { 'bonsai-api-version': 'experimental-v0' } });
};
const api = new Api('test-only-token');
await assert.rejects(api.runChecks(4));
await assert.rejects(api.runChecks(4), e => e instanceof ApiError && /\.bonsai\/config\.toml/.test(checksError(e)));
await api.runChecks(4);
assert.match(requests[0].url, /\/sessions\/4\/checks$/);
assert.deepEqual(Object.keys(requests[0].body), ['request_id'], 'the server picks the lane');
assert.equal(requests[0].body.request_id, requests[1].body.request_id);
assert.notEqual(requests[1].body.request_id, requests[2].body.request_id);

for (const kind of ['test', 'build']) {
  const hint = checksError({ code: 'checks_unavailable' }, kind);
  assert.ok(hint.includes('[verification].' + kind), hint);
  assert.ok(hint.includes('.bonsai/config.toml'));
}

console.log('running and fixing checks passed');

assert.match(checksError({code:'workspace_untrusted'}), /bonsai trust.*retry/i);

// A later answer can have no checks of its own. Do not silently attach an
// earlier pass to it, and never search forward from a pinned turn.
{
  const { lastChecks, historicalChecks } = await import(`${dir}/view.js`);
  const checkNote = (items, run) => historicalChecks(items, run).note;
  const finished = 1750000000000;
  const before = {kind:'completion', report:{
    ...run('passed', [{command:'cargo test', status:'passed', completed_at_ms:finished}]),
    status:'completed',
  }};
  const plain = {kind:'completion', report:{status:'completed', changed_files:[]}};
  const followup = {kind:'user',text:'Explain the answer'};
  const history = [before, followup];
  assert.equal(lastChecks(history), before);
  history.push(plain);
  assert.equal(lastChecks(history), before);
  assert.equal(lastChecks(history, plain), undefined);
  const stamp = new Date(finished).toLocaleString();
  assert.equal(checkNote(history, before), stamp + ' · No later edits recorded');
  history.push({kind:'tool', changes:{path:'new.rs'}});
  assert.equal(checkNote(history, before), stamp + ' · Files changed since');
  assert.equal(historicalChecks(history, before).label, 'Verification stale');
  history.pop();
  plain.report.changed_files.push(file);
  assert.equal(checkNote(history, before), stamp + ' · Files changed since');
  const unknown = {kind:'completion',report:run('passed',[{status:'passed'}],'stale')};
  history.push(unknown);
  assert.equal(lastChecks(history), unknown);
  assert.equal(checkNote(history, unknown), 'Time unknown · File state unknown');
  unknown.report.verification.workspace_changes_after_last_check = ['api.rs'];
  assert.equal(checkNote(history, unknown), 'Time unknown · Files changed since');
  assert.equal(lastChecks(history, before), before);
  assert.equal(checkNote(history, plain), undefined);
  assert.equal(lastChecks([plain]), undefined);
}

// A newer blocked check has no result. Keep the last actual command and
// its original output link, even when a provider reused a call id.
{
  const { lastChecks, historicalChecks } = await import(`${dir}/view.js`);
  const first = {kind:'tool',name:'bash',key:'original',id:'1',args:'{"command":"make"}',
    content:{type:'command',stdout:'passed',exit_code:0}};
  const done = {kind:'completion',report:run('passed',[{status:'passed',command:'make',tool_call_id:'1',exit_code:0}])};
  const blocked = {kind:'completion',report:run('blocked',[{status:'pending',command:'make'}],'blocked')};
  const turns = [first, done, {kind:'user'}, {...first,key:'next'}, blocked];
  assert.equal(lastChecks(turns),done);
  assert.equal(lastChecks(turns,blocked),undefined);
  assert.equal(historicalChecks(turns,done).checks[0].target,'original');
}
