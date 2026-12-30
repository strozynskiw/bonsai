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
  const why = (change, state = ready, from = preview) =>
    commitBlocked(from, commitRequest(from, { ...newDraft(), ...change }), state);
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

// The current check describes the entire checkout, never a partial commit.
{
  const fresh = '2/2 checks passed';
  let check_summary = fresh;
  const panel = new FinishPanel({ load: async () => ({ ...preview, check_summary }), rerender() {} });
  const form = () => panel.render(9, ready);
  panel.sync(9, 'a');
  await new Promise(resolve => setTimeout(resolve));
  const first = form();
  assert.match(first.text(), /Selected files · checks unverified/);
  assert.ok(!first.text().includes(fresh));
  const status = first.all().find(n => n.attributes.role === 'status');
  const toggle = name => {
    const file = first.field('finish:file:' + name);
    file.checked = !file.checked;
    file.dispatchEvent(new Event('change'));
  };
  toggle('mine.py');
  assert.equal(status.textContent, '', 'no verdict without a selection');
  assert.equal(status.hidden, true, 'no empty row');
  assert.match(first.text(), /Choose a file/);
  assert.equal(first.field('finish:commit').disabled, true);
  toggle('mine.py');
  assert.equal(status.hidden, false);
  assert.equal(status.textContent, 'Selected files · checks unverified');
  toggle('yours.py');
  assert.equal(status.textContent, 'Current files · ' + fresh);
  assert.ok(!panel.render(9, { idle:false }).text().includes(fresh));
  const previous = JSON.stringify(panel.key(9));
  check_summary = '<b>outdated</b>';
  panel.sync(9, 'b');
  assert.ok(!form().text().includes(fresh), 'hide prior verdict while refreshing');
  await new Promise(resolve => setTimeout(resolve));
  assert.notEqual(JSON.stringify(panel.key(9)), previous, 'checks can change without a new revision');
  assert.ok(form().text().includes('Current files · <b>outdated</b>'));
  const next = form();
  const mine = next.field('finish:file:mine.py');
  mine.checked = false;
  mine.dispatchEvent(new Event('change'));
  assert.ok(!next.text().includes('outdated'));
  assert.equal(next.field('finish:commit').disabled, false);
}

// Combined checks belong to the worktree. A different commit needs a
// warning even if the differing file was never touched by the session.
{
  const combined = document.createElement('div');
  combined.textContent = 'Combined result Verified';
  const base = { ...preview, source: 'worktree', check_summary: 'parent checks' };
  const previews = [{ ...base, replay_differs: true }, base];
  const panel = new FinishPanel({ load: async () => previews.shift(), rerender() {} });
  async function render(key) {
    panel.sync(9, key);
    await new Promise(resolve => setTimeout(resolve));
    const form = panel.render(9, { idle: true, combined });
    assert.match(form.text(), /Combined result Verified/);
    assert.doesNotMatch(form.text(), /parent checks/);
    assert.equal(form.field('finish:commit').disabled, false);
    return form;
  }
  const different = await render('a');
  const message = different.all().find(n => n.attributes.role === 'status');
  assert.match(message?.textContent ?? '', /Commit unverified.*worktree/i);
  assert.doesNotMatch((await render('b')).text(), /Commit unverified/);
}

// A worktree's form says what stays out, and offers no per-file choice.
{
  const evidence = 'Commit unverified · Worktree only · 2/2 checks passed';
  const lists = [
    { ...preview, source: 'worktree', builds_on: ['mine.py'], check_summary: evidence },
    { ...preview, source: 'worktree', builds_on: ['mine.py'], blocked: 'Commit those first.' },
  ];
  const panel = new FinishPanel({ load: async () => lists.shift(), commit: async () => {}, rerender: () => {} });
  panel.sync(9, 'a');
  await new Promise(resolve => setTimeout(resolve));
  let form = panel.render(9, { idle: true });
  assert.match(form.text(), /all 2 files/);
  const verdict = form.all().find(n => n.attributes.role === 'status');
  assert.equal(verdict.textContent, evidence, 'worktree checks are already scoped');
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

const saved = { branch: 'feat/x', commit: '0123456789ab', tip: '0123456789ab' };
const to = { revision: 'p1', branch: saved.branch, commit: saved.commit, remote: 'origin', url: 'https://github.com/ada/project.git',
  repository: 'ada/project', base: 'main', commits: ['feat: x'], commit_count: 1, pull_request: null, title: 'feat: x', body: 'Why', blocked: null };

// Returning to Review only reads Finish. The saved branch can differ from
// the checkout. Neither a checkout revision nor a cached PR is evidence.
{
  let last_commit = saved;
  const calls = [];
  const destinations = [() => to, () => { throw { code: 'publish_unavailable', detail: 'Offline' }; },
    () => { throw { code: 'changes_moved' }; }, () => ({ ...to, commit: 'another' }), () => ({ ...to, branch: 'other' })];
  const panel = new FinishPanel({
    load: async id => ({ ...preview, check_summary: 'checks unverified', files: id === 1 ? [file('calc.py', false)] : [], last_commit: id === 3 ? undefined : last_commit }),
    pullRequests: { get: id => id === 3 ? { state: 'open', checks: { failures: [] } } : null },
    commit: async () => calls.push('commit'),
    publish: async () => calls.push('publish'),
    destination: async id => { calls.push(id); return destinations.shift()(); },
    rerender: () => {},
  });
  const settle = () => new Promise(resolve => setTimeout(resolve));
  const refresh = async (id = 1) => {
    panel.refresh(id);
    panel.sync(id, 'a');
    await settle();
  };
  const form = (id = 1) => panel.render(id, { idle: true });
  const press = async key => {
    form().field('finish:' + key).dispatchEvent(new Event('click'));
    await settle();
  };
  for (const id of [1, 2, 3]) await refresh(id);
  assert.match(form().text(), /feat\/x/);
  assert.match(form().text(), /01234567/);
  assert.equal(form().field('finish:file:calc.py').checked, false);
  assert.doesNotMatch(form().text(), /checks unverified/, 'only unselected edits remain after save');
  assert.equal(form().field('finish:commit').disabled, true);
  assert.equal(form().field('finish:ask').disabled, false);
  assert.equal(panel.render(1, { idle: false }).field('finish:ask').disabled, true);
  assert.equal(form(2).field('finish:ask').disabled, false, 'clean tree');
  assert.equal(form(3).field('finish:ask'), undefined, 'no commit for this session');
  assert.deepEqual(calls, []);

  const message = form().field('finish:message');
  message.value = 'Unrelated work';
  message.dispatchEvent(new Event('input'));
  await press('ask');
  assert.match(form().text(), /ada\/project/);
  assert.equal(form().field('finish:push').disabled, false);
  await press('cancel');
  for (const reason of [/Offline/, /changed/, /changed/, /changed/]) {
    await press('ask');
    assert.match(form().text(), reason);
    assert.doesNotMatch(form().text(), /commit again/);
    assert.equal(form().field('finish:push'), undefined);
    await press('cancel');
  }
  assert.deepEqual(calls, [1, 1, 1, 1, 1]);

  let reply;
  destinations.push(() => new Promise(resolve => { reply = resolve; }));
  await press('ask');
  last_commit = { ...saved, tip: 'another' };
  await refresh();
  reply(to);
  await settle();
  assert.equal(form().field('finish:push'), undefined, 'late preview of a moved branch');
  assert.equal(form().field('finish:ask'), undefined);
  assert.match(form().text(), /feat\/x/);
  assert.match(form().text(), /changed|moved/);
  const oldKey = panel.key(1);
  last_commit = { ...saved, tip: null };
  await refresh();
  assert.notDeepEqual(panel.key(1), oldKey, 'saved branch changed independently of the checkout');
  assert.equal(form().field('finish:ask'), undefined);
  assert.match(form().text(), /feat\/x/);
  assert.match(form().text(), /unavailable/);
  assert.equal(form().field('finish:message').value, 'Unrelated work');

  last_commit = saved;
  await refresh();
  destinations.push(() => to);
  await press('ask');
  assert.ok(form().field('finish:push'));
  last_commit = undefined;
  await refresh();
  assert.equal(form().field('finish:push'), undefined, 'old destination is no longer available');
  assert.equal(form().field('finish:ask'), undefined);
  assert.deepEqual(calls, [1, 1, 1, 1, 1, 1, 1], 'no commit or publication');
}

// A branch refresh can invalidate the preview while a confirmed push is
// in flight. Its result still matters, even when the new tip is different.
{
  const settle = () => new Promise(resolve => setTimeout(resolve));
  let finish, last_commit = saved;
  const panel = new FinishPanel({
    load: async () => ({ ...preview, files: [], last_commit }),
    destination: async () => to,
    publish: () => new Promise(resolve => { finish = resolve; }),
    rerender: () => {},
  });
  const form = () => panel.render(4, ready);
  panel.sync(4, 'a');
  await settle();
  form().field('finish:ask').dispatchEvent(new Event('click'));
  await settle();
  form().field('finish:push').dispatchEvent(new Event('click'));
  last_commit = { ...saved, tip: 'later' };
  panel.sync(4, 'b');
  await settle();
  assert.equal(form().field('finish:push').disabled, true);
  finish({ created: true });
  await settle();
  assert.match(form().text(), /Pushed 01234567\. Draft PR opened\./);
  assert.equal(form().field('finish:ask'), undefined);
}

// A confirmed remote write is complete even if only the local link failed.
{
  const url = 'https://github.com/ada/project/pull/4';
  const settle = () => new Promise(resolve => setTimeout(resolve));
  let sent = 0;
  let last_commit = saved;
  const panel = new FinishPanel({
    load: async () => ({ ...preview, files: [], last_commit }),
    destination: async () => ({ ...to, pull_request: { number: 4, title: 'Update' } }),
    publish: async () => { sent++; return { url, created: false, linked: false }; },
    pullRequests: { get: () => null, refresh: () => assert.fail('no link to refresh') },
    rerender() {},
  });
  const form = () => panel.render(4, ready);
  panel.sync(4, 'a');
  await settle();
  form().field('finish:ask').dispatchEvent(new Event('click'));
  await settle();
  const push = form().field('finish:push');
  push.dispatchEvent(new Event('click'));
  await settle();
  assert.match(form().text(), /Pushed 01234567\. Session link not saved/);
  assert(form().text().includes(url));
  assert.equal(form().field('finish:push'), undefined);
  push.dispatchEvent(new Event('click'));
  assert.equal(sent, 1, 'a late activation does not repeat the push');
  last_commit = { ...saved, tip: 'later' };
  panel.sync(4, 'b');
  await settle();
  assert(form().text().includes(url), 'moving the branch must not erase the only receipt');
  assert.equal(form().field('finish:ask'), undefined);
  last_commit = { ...saved, commit: 'f'.repeat(40), tip: 'f'.repeat(40) };
  panel.sync(4, 'c');
  await settle();
  assert.ok(form().field('finish:ask'), 'a newly committed session tip has its own destination review');
  assert(form().text().includes(url), 'the earlier receipt stays available');
  assert.equal(sent, 1);
}

// A local commit can succeed while saving its session record fails.
// Never follow that receipt into an older destination.
{
  for (const last_commit of [undefined, saved, { ...saved, commit: 'newer' }]) {
    let reads = 0;
    const panel = new FinishPanel({
      load: async () => ({ ...preview, last_commit }),
      commit: async () => ({ branch: saved.branch, commit: 'newer', files: 1 }),
      destination: async () => { reads++; return to; },
      rerender: () => {},
    });
    panel.sync(2, 'a');
    await new Promise(resolve => setTimeout(resolve));
    panel.render(2, ready).field('finish:both').dispatchEvent(new Event('click'));
    await new Promise(resolve => setTimeout(resolve));
    assert.match(panel.render(2, ready).text(), /Committed .*newer/);
    assert.equal(reads, 0);
    if (!last_commit) assert.equal(panel.render(2, ready).field('finish:ask'), undefined);
  }
}

// Committing with a pull request stops at the destination: only a second,
// separate press sends anything.
{
  const settle = () => new Promise(resolve => setTimeout(resolve));
  const destinations = [to, { ...to, revision: 'p2' }];
  const answers = [() => { throw { code: 'changes_moved' }; }, () => ({ url: 'https://github.com/ada/project/pull/7', created: true })];
  const sent = [];
  const panel = new FinishPanel({
    load: async () => committed ? { ...preview, files: [], last_commit: saved } : preview,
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
  assert.match(render().text(), /Pushed 01234567\. Draft PR opened\./);
  assert.equal(render().field('finish:push'), undefined);

  destinations.push({ ...to, blocked: 'main is the default branch.' });
  const blocked = new FinishPanel({ load: async () => ({ ...preview, last_commit: saved }), commit: async () => ({ ...saved, files: 1 }),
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
  assert.equal(pullRequestText(pr({})), 'PR #7 · draft · no checks yet');
  assert.equal(pullRequestText(pr({}, {draft:false})), 'PR #7 · open · no checks yet');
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
  assert.equal(status.get(1), null, 'offline cannot carry green checks to a new revision');

  // A push may precede the matching PR head and the first check registration.
  reads.push(pr({}), pr({}), pr({pending: 1}), pr({failed: 1}));
  await status.refresh(1);
  assert(!pullRequestText(status.get(1)).includes('passed'));
  for (const [pending, failed] of [[0, 0], [1, 0], [0, 1]]) {
    assert.equal(waits.length, 1);
    waits.shift()();
    await settle();
    const checks = status.get(1).checks;
    assert.equal(checks.pending || 0, pending);
    assert.equal(checks.failed || 0, failed);
  }
  assert.equal(waits.length, 0, 'failures need no further polling');
  reads.push(pr({ passed: 1 }));
  await status.refresh(1);
  assert.equal(status.get(1).checks.passed, 1);
  await status.refresh(1);
  assert.equal(pullRequestText(status.get(1)), 'PR #7 · unavailable');
  assert.equal(status.get(1).checks.failures.length, 0);
  assert(!status.get(1).checks.passed);
  assert.equal(waits.length, 0, 'offline status does not poll itself');


  // A branch with no CI should not be queried forever.
  const due = [];
  let visible = true;
  let loads = 0;
  let resolveFirst;
  const empty = new PullRequests({
    load: async () => ++loads === 1 ? new Promise(resolve => { resolveFirst = resolve; }) : { pull_request: pr({}) },
    rerender() {}, watching: () => visible, wait: run => due.push(run),
  });
  const slow = empty.refresh(2);
  await empty.refresh(2);
  resolveFirst({pull_request: pr({passed: 1})});
  await slow;
  assert(!empty.get(2).checks.passed, 'late green result discarded');
  assert.equal(due.length, 1);
  visible = false;
  due.shift()();
  await settle();
  assert.equal(loads, 2, 'left the session');
  visible = true;
  empty.sync(2, 'new');
  await settle();
  assert.equal(due.length, 1);
  for (let i=0; due.length && i<6; i++) {
    due.shift()();
    await settle();
  }
  assert.equal(due.length, 0, 'stop when checks do not appear');
  const before = loads;
  await empty.refresh(2);
  assert.equal(loads, before + 1, 'manual refresh after waiting');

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

// Selecting another topic updates both untouched fields. An explicit edit to
// either field survives selection changes and a refreshed checkout.
{
  const parser = { message: 'Strip thousands separators before parsing values in parse_amount', suggested_branch: 'bonsai/strip-thousands-separators' };
  const guide = { message: 'Add a usage guide', suggested_branch: 'bonsai/add-a-usage-guide-2' };
  const mixed = { message: 'update selected files', suggested_branch: 'bonsai/update-selected-files' };
  const all = { message: 'add 2 files', suggested_branch: 'bonsai/add-2-files' };
  const shown = { ...preview, ...all, files: [file('parser.py', true), file('usage.md', true), file('local', false)],
    alternatives: { files: [parser, guide, { message: 'update local', suggested_branch: 'bonsai/update-local' }], mixed } };
  const panel = new FinishPanel({ load: async () => shown, rerender() {} });
  async function load(key) {
    panel.sync(42, key);
    await new Promise(resolve => setTimeout(resolve));
    return panel.render(42, ready);
  }
  let form = await load('later plan');
  const field = key => form.field('finish:' + key);
  function toggle(path) {
    const box = field('file:' + path);
    box.checked = !box.checked;
    box.dispatchEvent(new Event('change'));
  }
  function check({message, suggested_branch}) {
    assert.equal(field('message').value, message);
    assert.equal(field('branch').value, suggested_branch);
  }
  check(all);
  toggle('usage.md');
  check(parser);
  toggle('local');
  check(mixed);
  toggle('local');
  toggle('usage.md');
  toggle('parser.py');
  check(guide);
  field('message').value = 'My changes';
  field('message').dispatchEvent(new Event('input'));
  toggle('parser.py');
  check({ ...all, message: 'My changes' });
  field('branch').value = 'my-branch';
  field('branch').dispatchEvent(new Event('input'));
  toggle('usage.md');
  form = await load('renamed session');
  check({ message: 'My changes', suggested_branch: 'my-branch' });
}
console.log('finish checks passed');

assert.match(finishError({code:'workspace_untrusted'}), /bonsai trust.*retry/i);
