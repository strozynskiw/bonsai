import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { FinishPanel, PullRequests, pullRequestText, chosenFiles, commitBlocked, commitRequest, finishError, newDraft, receiptText } = await import(`${dir}/finish.js`);
const { Api } = await import(`${dir}/api.js`);
const { buildCommands } = await import(`${dir}/palette.js`);

const file = (path, owned) => ({ path, added: 3, removed: 1, kind: 'modified', owned });
const preview = {
  source: 'checkout', builds_on: [], revision: 'r1', branch: 'main', files: [file('mine.py', true), file('yours.py', false)],
  message: 'feat: add review example', suggested_branch: 'feat/add-review-example', blocked: null,
};
const ready = { idle: true, busy: false };

// The agent's files are in and the user's own edits are out, until chosen.
{
  const draft = newDraft();
  assert.deepEqual(commitRequest(preview, draft), {
    revision: 'r1', files: ['mine.py'], message: 'feat: add review example', branch: 'feat/add-review-example',
  });
  draft.choices.set('yours.py', true).set('mine.py', false);
  assert.deepEqual(chosenFiles(preview, draft), ['yours.py']);
  // A choice for a file that is gone never reaches the request.
  draft.choices.set('gone.py', true);
  assert.deepEqual(chosenFiles(preview, draft), ['yours.py']);
  draft.onCurrent = true;
  assert.equal('branch' in commitRequest(preview, draft), false);
}

// Every reason the button is off.
{
  const why = (change, state = ready, from = preview) => commitBlocked(from, { ...newDraft(), ...change }, state);
  assert.equal(why({}), '');
  assert.match(why({}, { idle: false, busy: false }), /agent/);
  assert.match(why({}, { idle: true, busy: true }), /Committing/);
  assert.match(why({ choices: new Map([['mine.py', false]]) }), /file/);
  assert.match(why({ message: ' \n' }), /message/);
  assert.match(why({ branch: ' ' }), /branch/);
  assert.match(why({ onCurrent: true }, ready, { ...preview, branch: null }), /No branch/);
  assert.equal(why({}, ready, { ...preview, blocked: 'Finish the merge first.' }), 'Finish the merge first.');
}

// A worktree goes in whole: it is removed afterwards.
{
  const draft = newDraft();
  draft.choices.set('mine.py', false);
  assert.deepEqual(chosenFiles({ ...preview, source: 'worktree' }, draft), ['mine.py', 'yours.py']);
}

assert.equal(receiptText({ commit: '0123456789ab', branch: 'feat/x', files: 1 }), 'Committed 1 file to feat/x · 01234567');
assert.equal(finishError({ code: 'finish_failed', detail: 'lint: no tabs' }), 'lint: no tabs');
assert.match(finishError({ code: 'changes_moved', detail: 'x' }), /changed since/);

// The panel keeps what was typed while the list refreshes, and a refused
// commit keeps both the form and Git's reason.
{
  class Node extends EventTarget {
    children = []; dataset = {}; attributes = {};
    constructor(tag) { super(); this.tag = tag; }
    append(...nodes) { this.children.push(...nodes); }
    setAttribute(name, value) { this.attributes[name] = value; }
    all() { return [this, ...this.children.flatMap(n => n.all())]; }
    field(focus) { return this.all().find(n => n.dataset.reviewFocus === focus); }
    text() { return this.all().map(n => n.textContent ?? '').join(' '); }
  }
  globalThis.document = { createElement: tag => new Node(tag) };
  const settle = () => new Promise(resolve => setTimeout(resolve));
  const lists = [preview, { ...preview, revision: 'r2' }, { ...preview, revision: 'r3' }, { ...preview, files: [] }];
  const requests = [];
  const answers = [() => { throw { code: 'finish_failed', detail: 'lint: no tabs' }; },
    () => ({ commit: '0123456789ab', branch: 'feat/x', files: 1 })];
  const panel = new FinishPanel({
    load: async () => lists.shift(),
    commit: async (id, request) => { requests.push([id, request]); return answers.shift()(); },
    rerender: () => {},
  });
  assert.equal(panel.loading(7), true);
  panel.sync(7, 'a');
  await settle();
  let form = panel.render(7, { idle: true });
  const message = form.field('finish:message');
  message.value = 'feat: my words';
  message.dispatchEvent(new Event('input'));
  panel.sync(7, 'a');
  assert.equal(lists.length, 3, 'an unchanged session is not read again');
  panel.sync(7, 'b');
  await settle();
  form = panel.render(7, { idle: true });
  assert.equal(form.field('finish:message').value, 'feat: my words');
  assert.equal(panel.render(7, { idle: false }).field('finish:commit').disabled, true);

  form.field('finish:commit').dispatchEvent(new Event('click'));
  form.field('finish:commit').dispatchEvent(new Event('click'));
  await settle();
  assert.equal(requests.length, 1, 'a double click commits once');
  assert.deepEqual([requests[0][0], requests[0][1].revision, requests[0][1].message], [7, 'r2', 'feat: my words']);
  form = panel.render(7, { idle: true });
  assert.match(form.text(), /lint: no tabs/);
  assert.equal(form.field('finish:message').value, 'feat: my words');

  form.field('finish:commit').dispatchEvent(new Event('click'));
  await settle();
  form = panel.render(7, { idle: true });
  assert.match(form.text(), /Committed 1 file to feat\/x/);
  assert.doesNotMatch(form.text(), /lint/);
  assert.equal(form.field('finish:commit'), undefined);
}

// A worktree's form says what stays out, and offers no per-file choice.
{
  const lists = [
    { ...preview, source: 'worktree', builds_on: ['mine.py'] },
    { ...preview, source: 'worktree', builds_on: ['mine.py'], blocked: 'Commit those first.' },
  ];
  const panel = new FinishPanel({ load: async () => lists.shift(), commit: async () => {}, rerender: () => {} });
  panel.sync(9, 'a');
  await new Promise(resolve => setTimeout(resolve));
  let form = panel.render(9, { idle: true });
  assert.match(form.text(), /all 2 files/);
  assert.match(form.text(), /uncommitted edits in mine\.py .* stay out/);
  assert.equal(form.field('finish:file:mine.py'), undefined);
  assert.equal(panel.stuck(9), false);
  panel.refresh(9);
  panel.sync(9, 'a');
  await new Promise(resolve => setTimeout(resolve));
  form = panel.render(9, { idle: true });
  assert.doesNotMatch(form.text(), /stay out/);
  assert.equal(form.field('finish:commit').disabled, true);
  assert.equal(panel.stuck(9), true);
}

// Committing with a pull request stops at the destination: only a second,
// separate press sends anything.
{
  const settle = () => new Promise(resolve => setTimeout(resolve));
  const to = { revision: 'p1', branch: 'feat/x', remote: 'origin', url: 'https://github.com/ada/project.git', repository: 'ada/project',
    base: 'main', commits: ['feat: x'], commit_count: 1, pull_request: null, title: 'feat: x', body: 'Why', blocked: null };
  const destinations = [to, { ...to, revision: 'p2' }];
  const answers = [() => { throw { code: 'changes_moved' }; }, () => ({ url: 'https://github.com/ada/project/pull/7', created: true })];
  const sent = [];
  const panel = new FinishPanel({
    load: async () => sent.length || committed ? { ...preview, files: [] } : preview,
    commit: async () => { committed = true; return { commit: '0123456789ab', branch: 'feat/x', files: 1 }; },
    destination: async () => destinations.shift(),
    publish: async (id, request) => { sent.push(request); return answers.shift()(); },
    rerender: () => {},
  });
  let committed = false;
  panel.sync(5, 'a');
  await settle();
  const render = () => panel.render(5, { idle: true });
  const press = focus => render().field(focus).dispatchEvent(new Event('click'));
  press('finish:both');
  await settle();
  await settle();
  assert.equal(sent.length, 0, 'a commit never pushes');
  assert.match(render().text(), /https:\/\/github\.com\/ada\/project\.git/);
  assert.match(render().text(), /Draft pull request in ada\/project, into main/);
  assert.match(render().text(), /Text\s*Why/, 'its text is shown before it is sent');
  const title = render().field('finish:title');
  title.value = 'feat: my title';
  title.dispatchEvent(new Event('input'));
  press('finish:push');
  await settle();
  assert.deepEqual(sent, [{ revision: 'p1', branch: 'feat/x', title: 'feat: my title', body: 'Why' }]);
  assert.match(render().text(), /destination changed/);
  assert.equal(render().field('finish:title').value, 'feat: my title');
  press('finish:push');
  await settle();
  assert.equal(sent[1].revision, 'p2', 'a moved destination is shown again before anything is sent');
  assert.match(render().text(), /opened a draft pull request/);
  assert.equal(render().field('finish:push'), undefined);

  destinations.push({ ...to, blocked: 'main is the default branch.' });
  const blocked = new FinishPanel({ load: async () => preview, commit: async () => ({ commit: 'c', branch: 'main', files: 1 }),
    destination: async () => destinations.shift(), publish: async () => assert.fail('blocked'), rerender: () => {} });
  blocked.sync(6, 'a');
  await settle();
  blocked.render(6, { idle: true }).field('finish:both').dispatchEvent(new Event('click'));
  await settle();
  await settle();
  const form = blocked.render(6, { idle: true });
  assert.equal(form.field('finish:push').disabled, true);
  assert.match(form.text(), /default branch/);

  destinations.push({ ...to, base: 'release/2026.12', repository: 'upstream/project',
    pull_request: { number: 7, title: 'Update the receipt' } });
  blocked.sync(7, 'b');
  await settle();
  blocked.render(7, { idle: true }).field('finish:both').dispatchEvent(new Event('click'));
  await settle();
  await settle();
  const update = blocked.render(7, { idle: true });
  assert.match(update.text(), /upstream\/project#7 into release\/2026\.12/);
  assert.match(update.text(), /Update the receipt/);
  assert.equal(update.field('finish:title'), undefined);
  assert.equal(update.field('finish:push').disabled, false);
  assert.equal(sent.length, 2, 'reading an update does not send anything');
}

// Pull request status: what matters most first, read again only while checks run.
{
  const pr = (checks, more) => ({ number: 7, url: 'u', title: 't', state: 'open', draft: true, checks: { passed: 0, failed: 0, pending: 0, cancelled: 0, failures: [], ...checks }, ...more });
  assert.equal(pullRequestText(pr({ passed: 3, failed: 1, pending: 1 })), 'PR #7 · 1 check failed');
  assert.equal(pullRequestText(pr({ passed: 3, pending: 1 })), 'PR #7 · checks running');
  assert.equal(pullRequestText(pr({ passed: 3 })), 'PR #7 · checks passed');
  assert.equal(pullRequestText(pr({ passed: 3, cancelled: 1 })), 'PR #7 · 1 check cancelled');
  assert.equal(pullRequestText(pr({ pending: 1, cancelled: 2 })), 'PR #7 · checks running');
  assert.equal(pullRequestText(pr({ failed: 1, cancelled: 2 })), 'PR #7 · 1 check failed');
  assert.equal(pullRequestText(pr({})), 'PR #7 · draft');
  assert.equal(pullRequestText(pr({ failed: 1 }, { state: 'merged' })), 'PR #7 · merged');

  const settle = () => new Promise(resolve => setTimeout(resolve));
  const reads = [pr({ pending: 1 }), pr({ passed: 1 })];
  const waits = [];
  let count = 0;
  const status = new PullRequests({ load: async () => { count++; const next = reads.shift(); if (!next) throw new Error('offline'); return { pull_request: next }; },
    rerender: () => {}, watching: () => true, wait: run => waits.push(run) });
  status.sync(1, 'a');
  status.sync(1, 'a');
  await settle();
  assert.equal(count, 1);
  waits.shift()();
  await settle();
  assert.equal(status.get(1).checks.passed, 1);
  assert.equal(waits.length, 0, 'finished checks are not polled');
  status.sync(1, 'b');
  await settle();
  assert.equal(status.get(1).checks.passed, 1, 'a failed read keeps what was known');
}

// A refused commit is a new request next time; a lost answer is the same one.
{
  const ids = [];
  const answers = [
    () => ({ ok: false, status: 409, headers: new Headers({ 'bonsai-api-version': 'experimental-v0' }), json: async () => ({ error: { code: 'finish_failed', message: 'hook' } }) }),
    () => { throw new TypeError('network'); },
    () => ({ ok: true, status: 200, headers: new Headers({ 'bonsai-api-version': 'experimental-v0' }), json: async () => ({ commit: 'c' }) }),
  ];
  const real = globalThis.fetch;
  globalThis.fetch = async (url, options) => { ids.push(JSON.parse(options.body).request_id); return answers.shift()(); };
  const api = new Api('token');
  const request = { revision: 'r1', files: ['a'], message: 'm' };
  await assert.rejects(api.commit(1, request));
  await assert.rejects(api.commit(1, request));
  await api.commit(1, request);
  globalThis.fetch = real;
  assert.notEqual(ids[0], ids[1]);
  assert.equal(ids[1], ids[2]);
}

// Typing "commit" in the palette finds the form, except mid-run.
{
  const ids = session => buildCommands({ session, sessions: [], mac: false }, { finish() {}, newSession() {}, home() {} }).map(c => c.id);
  const idle = { id: 1, running: false, readOnly: false };
  assert.ok(ids(idle).includes('finish'));
  assert.ok(!ids({ ...idle, running: true }).includes('finish'));
  assert.ok(ids({ ...idle, worktree: true }).includes('finish'));
}
console.log('finish checks passed');
