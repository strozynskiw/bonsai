import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { ReviewView, composeMessage, diffRows, loadComments } = await import(`${dir}/review.js`);

class Element extends EventTarget {
  constructor(tag = 'div') { super(); this.tagName = tag; }
  children = [];
  get childElementCount() { return this.children.length; }
  dataset = {};
  classList = { contains: name => this.className?.split(' ').includes(name) };
  setAttribute(name, value) { this[name] = value; }
  append(...nodes) {
    for (let node of nodes) {
      if (typeof node === 'string') node = document.createTextNode(node);
      if (!(node instanceof Element)) continue;
      node.remove();
      node.parentElement = this;
      this.children.push(node);
    }
  }
  remove() {
    if (!this.parentElement) return;
    const siblings = this.parentElement.children;
    siblings.splice(siblings.indexOf(this), 1);
    this.parentElement = null;
  }
  replaceWith(node) {
    this.parentElement.insertBefore(node, this);
    this.remove();
  }
  replaceChildren(...nodes) {
    for (const child of [...this.children]) child.remove();
    this.children = [];
    this.append(...nodes);
  }
  prepend(node) { this.insertBefore(node, this.children[0]); }
  querySelector(selector) {
    return this.all().slice(1).find(node => selector.startsWith('.') && node.classList.contains(selector.slice(1))) ?? null;
  }
  closest(selector) {
    if (this.tagName === selector) return this;
    return this.parentElement?.closest(selector) ?? null;
  }
  insertBefore(node, before) {
    node.remove();
    const index = this.children.indexOf(before);
    if (before && index < 0) throw new Error('NotFoundError: insertBefore needs a child of this node');
    node.parentElement = this;
    this.children.splice(index < 0 ? this.children.length : index, 0, node);
  }
  all() { return [this, ...this.children.flatMap(child => child.all())]; }
  contains(node) { return this.all().includes(node); }
  querySelectorAll(selector) {
    const field = selector === '[data-review-focus]' ? 'reviewFocus' : 'paneName';
    return this.all().filter(node => node.dataset[field]);
  }
  getClientRects() { return [{}]; }
  focus() { document.activeElement = this; this.dispatchEvent(new Event('focus')); }
  scrollIntoView() {}
  showModal() { this.open = true; }
  close() { this.open = false; this.dispatchEvent(new Event('close')); }
  click() { if (!this.disabled) this.dispatchEvent(new Event('click')); }
}
globalThis.HTMLTextAreaElement = class extends Element {
  setSelectionRange(start, end, direction) {
    this.selectionStart = start;
    this.selectionEnd = end;
    this.selectionDirection = direction;
  }
  input(value) { this.value = value; this.dispatchEvent(new Event('input')); }
  press(key, flags = {}) {
    this.dispatchEvent(Object.assign(new Event('keydown', { cancelable: true }), { key, ...flags }));
  }
};
globalThis.document = {
  activeElement: null, addEventListener() {},
  createDocumentFragment: () => new Element(),
  createTextNode: text => Object.assign(new Element(), { textContent: text }),
  createElement: tag => tag === 'textarea' ? new HTMLTextAreaElement(tag) : new Element(tag),
};
const storage = new Map();
globalThis.window = new EventTarget();
globalThis.localStorage = { getItem: key => storage.get(key), setItem: (key, value) => storage.set(key, value) };

const root = new Element();
const find = text => root.all().find(node => node.textContent === text);
const click = text => {
  const button = find(text);
  assert.ok(button && !button.disabled, text);
  button.click();
};
const file = (path, content) => ({ path, added_lines: 1, hunks: [{ lines: [{ kind: 'added', new_line: 1, content }] }] });
const items = [{ kind: 'tool', key: 't', diff: { ...file('a', 'one'), additional_files: [file('b', 'two')] } }];
function selection(session, text) {
  const { id, path, anchor, line, end, removed, replyTo } = loadComments(session).find(c => c.text === text);
  return { id, path, anchor, line, end, removed, replyTo };
}
const messages = [];
const previews = [];
let id, locked = false, finish;
const render = () => view.render({ id, items }, 'Review session', id === 3 ? { id, worktree: { id: 'w' } } : null, { locked });
const wide = new EventTarget();
wide.matches = true;
globalThis.matchMedia = () => wide;
const view = new ReviewView(root, {
  rerender: render,
  send: (id, request) => new Promise(resolve => { messages.push(request); finish = resolve; }),
  preview: () => new Promise(resolve => previews.push(resolve)),
});
function open(session) {
  id = session;
  view.open(session);
  render();
}
const line = code => {
  const row = root.all().find(node => node.classList.contains('diff-row') && node.children.at(-1).textContent === '+ ' + code);
  row.click();
  assert.ok(document.activeElement instanceof HTMLTextAreaElement);
  return document.activeElement;
};
open(1);
assert.equal(root.all().find(n => n.dataset.reviewFocus === 'back').className, 'back-button');
assert.ok(find('Review'));
assert.ok(!find('0 comments'));
line('one').input('Why?');
assert.ok(find('1 comment · 1 unsaved'));
assert.ok(root.all().some(n => n['aria-description'] === 'a, 1 open comment'));
document.activeElement.setSelectionRange(1, 3, 'backward');
document.activeElement.dispatchEvent(new Event('blur'));
find('Fix').dispatchEvent(Object.assign(new Event('keydown'), { key: 'ArrowLeft' }));
assert.equal(document.activeElement, find('Ask'));
assert.equal(find('Ask').tabIndex, 0);
assert.equal(find('Fix').tabIndex, -1);
click('Files');
assert.equal(root.dataset.pane, 'files');
assert.equal(find('Files')['aria-pressed'], 'true');
view.root.all().find(node => node.title?.startsWith('b ·')).click();
assert.equal(root.dataset.pane, 'diff');
line('two').input('private');
click('Note');
assert.ok(!find('Send now'));
line('two').press('Enter', { metaKey: true });
assert.equal(view.openComments().length, 0);
assert.equal(composeMessage(loadComments(1)), '');
click('Comments & report');
assert.equal(root.dataset.pane, 'side');
const commentRow = title => root.all().find(node => node.classList.contains('comment-row') &&
  node.all().some(n => n.textContent === title));
commentRow('Why?').click();
assert.equal(document.activeElement.value, 'Why?');
const caret = () => {
  const { selectionStart, selectionEnd, selectionDirection } = document.activeElement;
  return [selectionStart, selectionEnd, selectionDirection];
};
assert.deepEqual(caret(), [1, 3, 'backward'], 'a selection stays with its draft across intent and file changes');
assert.equal(find('Ask')['aria-checked'], 'true');
document.activeElement.press('Enter', { ctrlKey: true, isComposing: true });
assert.equal(view.openComments().length, 0);
document.activeElement.press('Enter', { ctrlKey: true });
assert.equal(view.openComments().length, 1);
assert.doesNotMatch(composeMessage(loadComments(1), { id, title: 'test' }), /private/);
click('Review & send (1)');
const questionDialog = root.querySelector('.review-batch');
assert.ok(questionDialog.open);
assert.equal(questionDialog.all().filter(n => n.className === 'batch-item').length, 1);
assert.ok(!questionDialog.all().some(n => n.textContent === 'private'));
wide.matches = false;
wide.dispatchEvent(new Event('change'));
assert.equal(root.querySelector('.review-batch'), questionDialog);
wide.matches = true;
wide.dispatchEvent(new Event('change'));
questionDialog.close();
click('Edit');
assert.equal(view.openComments().length, 0, 'exclude originals while editing');
document.activeElement.input('discard');
assert.ok(find('2 comments · 1 note · 1 unsaved'), 'editing replaces the saved entry in the count');
document.activeElement.setSelectionRange(2, 2, 'none');
document.activeElement.press('Escape');
assert.ok(commentRow('discard'), 'Escape leaves unfinished text available');
commentRow('discard').click();
assert.deepEqual(caret(), [2, 2, 'none'], 'Escape preserves the caret before rebuilding the row');
click('Cancel');
assert.equal(view.openComments()[0].text, 'Why?');
click('Edit');
document.activeElement.input('Revised');
open(2);
assert.equal(view.entries().length, 0);
line('one').input('Other');
open(1);
assert.equal(line('one').value, 'Revised');
click('Save changes');
assert.equal(loadComments(1).length, 2);
locked = true;
render();
assert.equal(find('Ask read-only').disabled, true);
await view.send(view.openComments());
assert.equal(messages.length, 0);
locked = false;
render();
const sending = view.send(view.openComments());
await view.send(view.openComments());
assert.equal(messages.length, 1);
assert.deepEqual(messages[0], {questions:[{location:'a:1',code:'one',text:'Revised',source:selection(1,'Revised')}]});
open(2);
assert.equal(line('one').value, 'Other');
finish();
await sending;
assert.deepEqual(loadComments(1).map(c => c.state), ['note', 'sent']);
assert.equal(loadComments(1)[1].readOnly, true);
assert.equal(view.requests(1).get('Read-only review questions\n\n1. a:1\nRevised\none')[0].readOnly, true);
assert.deepEqual(loadComments(2), []);

// An earlier preview with the same signature must not replace the reopened view.
open(3);
open(1);
open(3);
const preview = content => ({ files: [file('c', content)], merge: { status: 'clean' } });
previews[1](preview('current'));
await Promise.resolve();
previews[0](preview('old'));
await Promise.resolve();
line('current').input('Worktree draft');
open(3);
previews[2](preview('moved'));
await Promise.resolve();
assert.ok(find('Earlier diff · line 1'));
assert.ok(find('current'));
assert.ok(find('+ moved'));
assert.equal(root.all().find(node => node instanceof HTMLTextAreaElement).value, 'Worktree draft');
assert.equal(line('moved').value, '', 'the same worktree coordinates now point to different code');
document.activeElement.input('Review the new version');
assert.equal(view.current.drafts.size, 2);
assert.ok(commentRow('Review the new version'), 'show the new draft while typing');
commentRow('Worktree draft').click();
assert.equal(document.activeElement.value, 'Worktree draft');
document.activeElement.press('Enter', { ctrlKey: true });
assert.deepEqual(view.openComments().map(c => [c.code, c.text]), [['current', 'Worktree draft']]);
assert.equal(line('moved').value, 'Review the new version');
document.activeElement.press('Escape');
assert.equal(view.current.drafts.size, 1);
click('Cancel');
assert.equal(view.current.drafts.size, 0);
click('Delete');
assert.equal(view.openComments().length, 0);
click('Undo delete');
assert.equal(view.openComments()[0].text, 'Worktree draft');
click('Delete');
// Sending from stored history resumes that agent, and only that agent.
const { createSessionViews } = await import(`${dir}/session-views.js`);
const session = { id: 8, items };
const sent = [];
const state = { session, sessions: [], api: { fixReview: async (id, comments) => {
  assert.deepEqual(comments, [{intent:'fix',path:'a',range:'1',code:'one',text:'Follow up',source:selection(8,'Follow up')}]);
  sent.push(id);
  return {run_id:'review-8'};
} } };
const dom = { review: root, pullRequest: new Element(), plan: new Element(), library: new Element(), planSection: new Element() };
let resume;
globalThis.matchMedia = () => new EventTarget();
const waiting = [];
const views = createSessionViews({
  openWaiting: (id, target) => waiting.push({id, target}),
  state, dom, goHome() {},
  schedule: () => views.render(state.session, null, false),
  chat: { rewindBlocked: () => false, ensureLive: () => new Promise(resolve => { resume = resolve; }),
    revealItem: node => { restoredPosition = node; },
    focusConsole: action => { state.reviewing = false; globalThis.requestAnimationFrame?.(action); } },
});
views.openReview('a');
line('one').input('Follow up');
click('Send now');
assert.deepEqual(sent, []);
state.session = { id: 9, items };
state.reviewing = false;
resume(true);
await new Promise(resolve => setImmediate(resolve));
assert.deepEqual(sent, []);
assert.equal(loadComments(8)[0].state, 'draft');
state.session = session;
views.openReview('a');
click('Send now');
resume(true);
await new Promise(resolve => setImmediate(resolve));
assert.deepEqual(sent, [8]);
assert.equal(loadComments(8)[0].state, 'sent');
assert.equal(state.reviewing, false);
assert.equal(state.followTail, true);
const sentComment = loadComments(8)[0];
assert.equal(sentComment.runId, 'review-8');
const request = views.reviewRequests(8).get(composeMessage([sentComment]));
assert.equal(request[0].scoped, true);
assert.equal(composeMessage([sentComment]), 'Review fixes for ["a"]\n\n1. Fix — a:1\nFollow up\none');
assert.equal(request[0].location, 'a:1');
assert.equal(request[0].id, sentComment.id);
assert.equal(views.reviewRequests(9).size, 0);
request[0].toggle();
assert.ok(!loadComments(8)[0].resolved, 'an inactive chat cannot resolve a comment');
views.openReview('a', {dataset:{reviewTarget:'comment:' + sentComment.id}});
assert.equal(document.activeElement.dataset.reviewFocus, 'comment:' + sentComment.id);
assert.ok(find('1 comment · 1 sent'));
session.state = 'running';
session.runId = 'other-run';
views.render(session, null, false);
assert.ok(find('1 comment · 1 sent'), 'a later run never owns a previous request');
session.runId = 'review-8';
views.render(session, null, false);
assert.ok(find('fixing…'));
assert.ok(find('1 comment · 1 in progress'));
line('one').input('Follow up after the run');
assert.equal(find('Send now').disabled, true);
assert.equal(find('Add to review').disabled, false);
session.pending = [{kind:'permission',request_id:27}];
views.render(session, null, false);
assert.equal(document.activeElement.value, 'Follow up after the run');
assert.ok(find('needs you'));
click('Cancel');
click('View approval');
assert.deepEqual(waiting, [{id:8,target:{run_id:'review-8',request_id:27}}]);
session.pending = [{kind:'question',request_id:28}];
views.render(session, null, false);
assert.ok(!find('View approval'));
click('View question');
assert.deepEqual(waiting[1], {id:8,target:{run_id:'review-8',request_id:28}});
session.stopping = true;
views.render(session, null, false);
assert.ok(find('stopping'));
assert.ok(!find('View question'));
session.pending = [];
session.stopping = false;
session.state = 'idle';
const aborted = [...items, {kind:'user',key:'asked',text:composeMessage([sentComment])},
  {kind:'assistant',key:'partial',text:'Partial output'}];
session.items = [...aborted, {kind:'completion',key:'aborted',report:{status:'interrupted'}}];
views.render(session, null, false);
assert.ok(find('stopped'));
assert.ok(find('View run result'));
assert.ok(!find('Partial output'));
assert.ok(find('1 unresolved'));
session.items = [...aborted, {kind:'completion',key:'reply',report:{status:'completed'}}];
views.render(session, null, false);
assert.ok(!find('View run result'));
assert.ok(find('No diff recorded for this file in the reply.'));
session.items = [ ...aborted.slice(0,-1), {kind:'completion',key:'reply',report:{status:'completed'}} ];
views.render(session, null, false);
assert.ok(find('no reply'));
session.items = [...items,
  {kind:'user', key:'request', text:composeMessage([sentComment])},
  {kind:'tool', key:'initial', diff:{...file('a', 'first pass'), truncated:true}},
  {kind:'tool', key:'fix', diff:file('a','simpler')},
  {kind:'tool', key:'run-check', id:'cmd', name:'bash', args:'{"command":"cargo test"}',
    content:{type:'command',exit_code:101,stderr:'failure'}},
  {kind:'assistant', key:'answer', text:'This is the reply.'},
  {kind:'completion', key:'done', report:{status:'completed', verification:{
    status:'failed', checks:[{command:'cargo test', status:'failed', exit_code:101, tool_call_id:'cmd'}],
  }}},
  {kind:'user', key:'other', text:'Next task'},
  {kind:'completion', key:'later', report:{status:'completed'}},
];
views.render(session, null, false);
assert.ok(find('1 comment · 1 with a reply'));
assert.ok(find('This is the reply.'));
assert.ok(find('cargo test'));
assert.ok(find('failed · exit 101'));
assert.equal(find('View output').dataset.checkTarget, 'run-check', 'use the original check even after another run finishes');
const compare = root.all().find(n => n.className === 'compare-edits');
assert.equal(compare.children.length, 1, 'long comparisons are built on demand');
assert.ok(find('Compare 2 edits with original lines'));
compare.open = true;
compare.dispatchEvent(new Event('toggle'));
compare.dispatchEvent(new Event('toggle'));
assert.equal(compare.children.length, 2);
const compared = compare.all().map(n => n.textContent).filter(Boolean);
assert.ok(compared.includes(sentComment.code));
assert.ok(compared.includes('Diff truncated by the server'));
assert.ok(!find('Accept fix'));
assert.deepEqual(compared.filter(t => t.startsWith('+ ')), ['+ first pass', '+ simpler']);
const [earlier, latest] = compare.all().filter(n => n.dataset.reviewPath);
assert.equal(earlier.dataset.reviewTarget, 'line:initial:0:0:0');
assert.equal(latest.dataset.reviewTarget, 'line:fix:0:0:0');
earlier.click();
assert.equal(document.activeElement.dataset.reviewFocus, 'composer:initial:0:0:0');
assert.equal(document.activeElement.value, '', 'the original thread stays separate');
document.activeElement.input('Review the first pass');
latest.click();
assert.equal(document.activeElement.value, 'Review the first pass', 'detached comparisons are inert');
click('Cancel');
const lastPreview = () => root.all().find(n => n.classList.contains('edit-preview')).all().find(n => n.dataset.reviewPath);
const oldPreview = lastPreview();
session.items = structuredClone(session.items);
views.render(session, null, false);
assert.notEqual(lastPreview(), oldPreview, 'a refreshed snapshot replaces stale controls even with identical edit keys');
lastPreview().click();
assert.equal(document.activeElement.dataset.reviewFocus, 'composer:fix:0:0:0');
click('Cancel');
assert.equal(loadComments(8).length, 1, 'opening a line never sends or resolves the original');
assert.ok(!find('Edited again · View latest'));
session.items.push({kind:'tool',key:'later-edit',diff:{...file('b','unrelated'),additional_files:[file('a','latest')]}});
views.render(session, null, false);
click('Edited again · View latest');
assert.equal(document.activeElement.dataset.reviewFocus, 'edit:later-edit:1');
assert.equal(document.activeElement.textContent, 'Edit 4 of 4');
const picker = root.all().find(n => n.dataset.reviewFocus === 'edit-picker');
assert.equal(picker['aria-label'], 'Jump to edit in a');
assert.equal(picker.children.length, 5);
assert.equal(picker.children.at(-1).textContent, 'Edit 4 (latest) · +1 −0');
picker.selectedIndex = 2;
picker.dispatchEvent(new Event('change'));
assert.equal(document.activeElement.dataset.reviewFocus, 'edit:initial:0');
assert.equal(picker.selectedIndex, 0);
const origin = new Element();
origin.dataset.reviewTarget = 'latest';
origin.isConnected = true;
dom.transcript = new Element();
dom.transcript.append(origin);
let restoredPosition;
views.openReview('a', origin);
assert.equal(document.activeElement.dataset.reviewFocus, 'edit:later-edit:1');
globalThis.requestAnimationFrame = callback => callback();
views.closeReview();
delete globalThis.requestAnimationFrame;
assert.equal(document.activeElement, origin);
assert.equal(restoredPosition, origin, 'Back reveals the original control after a reflow');
let returns = 0, afterFrame;
globalThis.requestAnimationFrame = callback => { afterFrame = callback; };
views.openReview('a', origin, () => returns++);
views.closeReview();
assert.equal(returns, 0, 'wait for chat to render before opening the panel');
afterFrame();
assert.equal(returns, 1);
views.openReview('a', origin, () => returns++);
views.closeReview();
state.session = { ...session, id: session.id + 1 };
afterFrame();
assert.equal(returns, 1, 'a previous session must never reopen its run details');
state.session = session;
delete globalThis.requestAnimationFrame;
views.openReview('a');
session.items.pop();
views.render(session, null, false);
assert.ok(!find('Edited again · View latest'));
assert.ok(find('1 unresolved'));
assert.equal(root.all().filter(node => node.textContent === 'replied').length, 2);
click('Resolve');
assert.equal(loadComments(8)[0].resolved, true);
assert.equal(loadComments(8)[0].state, 'sent', 'review status is separate from delivery');
assert.ok(find('1 comment · 1 resolved'));
assert.ok(!find('1 unresolved'));
assert.equal(views.stepRequest(1), false);
assert.ok(!find('Reply'));
click('Reopen');
assert.equal(loadComments(8)[0].resolved, false);
assert.ok(find('1 comment · 1 with a reply'));
const complete = session.items.filter(item => item.key !== 'initial');
session.items = complete;
views.render(session, null, false);
const inspect = () => {
  const details = root.all().find(n => n.className === 'compare-edits');
  details.open = true;
  details.dispatchEvent(new Event('toggle'));
};
assert.ok(!find('Accept fix'));
inspect();
click('Accept fix');
assert.ok(find('1 comment · 1 accepted'));
assert.ok(find('accepted'));
assert.ok(!find('1 unresolved'));
assert.equal(document.activeElement.dataset.reviewFocus, 'comment:' + sentComment.id);
const decision = new ReviewView(new Element(), {rerender() {}}).requests(8).get(composeMessage([sentComment]))[0];
assert.ok(decision.resolved && decision.accepted);
click('Reopen');
assert.equal(loadComments(8)[0].accepted, false);
assert.ok(find('1 unresolved'));
session.items = [...complete, {kind:'tool',key:'newer',diff:file('a','newer')}];
views.render(session, null, false);
inspect();
assert.ok(!find('Accept fix'), 'a later edit supersedes this comparison');
session.items = complete;
views.render(session, null, false);
const follow = {dataset:{reviewTarget:'reply:' + sentComment.id}};
views.openReview('a', follow);
assert.equal(document.activeElement.dataset.reviewFocus, 'composer:' + sentComment.anchor);
assert.ok(find('Reply · line 1'));
assert.ok(find('Ask read-only').disabled);
document.activeElement.input('Is this the simplest version?');
views.openReview('a', follow);
assert.equal(document.activeElement.value, 'Is this the simplest version?');
assert.equal(find('Ask read-only').disabled, false);
click('Cancel');
assert.equal(document.activeElement.dataset.reviewFocus, 'comment:' + sentComment.id);
line('one').input('An unrelated draft');
views.openReview('a', follow);
assert.equal(document.activeElement.value, 'An unrelated draft');
assert.ok(find('Finish or cancel the existing draft on these lines before replying.'));
assert.ok(!find('Reply · line 1'));
click('Cancel');
views.openReview('b', follow);
assert.equal(document.activeElement.textContent, 'Review');
assert.ok(!find('Reply · line 1'));
session.items = items;
assert.deepEqual(sent, [8], 'opening and resolving never send a request');
views.openReview('b', {dataset:{reviewTarget:'edit:t:1'}});
assert.equal(document.activeElement.dataset.reviewFocus, 'diff-body');
assert.ok(!root.all().some(n => n.dataset.reviewFocus === 'edit-picker'));
items.push({kind:'tool', key:'revision', diff:file('a','new')});
const { renderEditPreview } = await import(`${dir}/view.js`);
const shortcut = renderEditPreview(items.at(-1).diff, 'revision', 0).all().find(n => n.dataset.reviewPath);
views.openReview('a', shortcut);
assert.equal(document.activeElement.dataset.reviewFocus, 'composer:revision:0:0:0');
document.activeElement.input('Keep this draft');
views.openReview('a', shortcut);
assert.equal(document.activeElement.value, 'Keep this draft');
click('Cancel');
assert.equal(document.activeElement.dataset.reviewFocus, 'line:revision:0:0:0');
views.openReview('a', {dataset:{reviewTarget:'edit:revision:0'}});
assert.equal(document.activeElement.textContent, 'Edit 2 of 2');
views.openReview('a', {dataset:{reviewTarget:'edit:missing:0'}});
assert.equal(document.activeElement.textContent, 'Review');
items.pop();
const reopened = new ReviewView(new Element(), {rerender() {}});
const restored = reopened.requests(8).get(composeMessage([sentComment]));
const data = ({toggle, ...fields}) => fields;
assert.deepEqual(restored.map(data), request.map(data));
// A reloaded chat can resolve before opening Review for the first time.
restored[0].toggle();
assert.equal(loadComments(8)[0].resolved, true);
assert.equal(restored[0].resolved, true);
restored[0].toggle();
assert.equal(loadComments(8)[0].resolved, false);
assert.deepEqual(sent, [8]);

// An acknowledged send must not steal focus from a different review that
// opened in the meantime, even when it happens to be the very same file.
let acknowledge;
state.api.fixReview = () => new Promise(resolve => { acknowledge = resolve; });
state.followTail = false;
line('one').input('Another fix');
click('Send now');
resume(true);
await new Promise(resolve => setImmediate(resolve));
views.openReview('a');
acknowledge();
await new Promise(resolve => setImmediate(resolve));
assert.equal(state.reviewing, true);
assert.equal(state.followTail, false);
assert.equal(loadComments(8).at(-1).state, 'sent');

// Failed sends leave a retryable draft in Review.
state.api.fixReview = async () => { throw { code: 'message_conflict' }; };
line('one').input('Retry this one');
click('Send now');
resume(true);
await new Promise(resolve => setImmediate(resolve));
assert.equal(state.reviewing, true);
assert.equal(loadComments(8).at(-1).state, 'draft');
assert.ok(find('Send now'));
console.log('Review navigation, editing, privacy, resume and async isolation passed');

// An Ask can be sent without releasing any pending Fix, even on a retry.
state.session = { id: 10, items };
const asked = [];
state.api.askReview = async (id, questions) => {
  asked.push({id, questions});
  if (asked.length === 1) throw {code:'message_conflict'};
  return {run_id:'ask-10'};
};
views.openReview('a');
line('one').input('Change this');
click('Add to review');
line('one').input('Why this value?');
click('Ask');
click('Add to review');
for (let i = 0; i < 2; i++) {
  click('Review & send (2)');
  const dialog = root.querySelector('.review-batch');
  const inputs = dialog.all().filter(n => n.tagName === 'input');
  assert.equal(inputs.length, 3);
  assert.ok(find('Send review (2)'));
  click('Clear');
  assert.equal(find('Ask read-only (0)').disabled, true);
  click('Fixes only');
  assert.ok(find('Send review (1)'));
  click('Questions only');
  assert.equal(inputs[0].checked, false);
  assert.ok(find('Read-only. No files will change.'));
  click('Ask read-only (1)');
  resume(true);
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(asked[i], {id:10, questions:[{location:'a:1',code:'one',text:'Why this value?',source:selection(10,'Why this value?')}]});
  assert.deepEqual(loadComments(10).map(c => c.state), ['draft', i ? 'sent' : 'draft']);
}
assert.equal(state.reviewing, false);
assert.equal(views.reviewRequests(10).get('Read-only review questions\n\n1. a:1\nWhy this value?\none')[0].readOnly, true);

Object.assign(state.session, {state:'running',runId:'ask-10'});
views.openReview('a');
assert.ok(find('answering…'));
assert.equal(find('Send now').disabled, true);
click('Review & send (1)');
assert.equal(find('Send review (1)').disabled, true);
assert.ok(find('Send when the agent is idle.'));
const batch = root.querySelector('.review-batch');
const [fixCheck, newAgent] = batch.all().filter(n => n.tagName === 'input');
newAgent.checked = true;
batch.dispatchEvent(new Event('change'));
assert.equal(find('Start agent (1)').disabled, false);
fixCheck.checked = false;
batch.dispatchEvent(new Event('change'));
assert.equal(find('Start agent (0)').disabled, true);
batch.close();
state.session.state = 'idle';
views.openReview('a');
line('one').input('Explain this');
click('Ask');
click('Add to review');
let mixed;
state.api.fixReview = async (id, comments) => { mixed = comments; };
click('Review & send (2)');
click('Send review (2)');
resume(true);
await new Promise(resolve => setImmediate(resolve));
assert.deepEqual(mixed, [
  {intent:'fix',path:'a',range:'1',code:'one',text:'Change this',source:selection(10,'Change this')},
  {intent:'ask',path:'a',range:'1',code:'one',text:'Explain this',source:selection(10,'Explain this')},
]);
assert.equal(views.reviewRequests(10).get('Review fixes for ["a"]\n\n1. Fix — a:1\nChange this\none\n\n2. Ask — a:1\nExplain this\none').length, 2);

// Context stays visible while the shell hides its separate Context panel.
const lines = [
  { kind: 'context', old_line: 2, new_line: 2, content: 'first' },
  { kind: 'removed', old_line: 3, content: 'before' },
  { kind: 'added', new_line: 3, content: 'after' },
  { kind: 'added', new_line: 4, content: 'extra' },
  { kind: 'context', old_line: 4, new_line: 5, content: 'last' },
  { kind: 'removed', old_line: 5, content: 'deleted' },
];
assert.deepEqual(diffRows(lines, true), [[0], [1, 2], [3], [4], [5]]);
assert.deepEqual(diffRows(lines, false), lines.map((_, i) => [i]));
items[0].diff.hunks = [{ lines }, { lines: [{ kind: 'added', new_line: 28, content: 'next' }] }];
open(11);
assert.equal(find('Unified')['aria-pressed'], 'true');
const rows = () => root.all().filter(n => n.classList.contains('diff-row'));
function move(key, index, flags = {}) {
  const event = Object.assign(new Event('keydown', { cancelable: true }), { key, ...flags });
  document.activeElement.dispatchEvent(event);
  assert.equal(event.defaultPrevented, !Object.keys(flags).length);
  assert.equal(document.activeElement, rows()[index], key);
  assert.deepEqual(rows().filter(row => row.tabIndex === 0), [rows()[index]]);
}
assert.deepEqual(rows().map(row => row.tabIndex), [0, -1, -1, -1, -1, -1, -1]);
rows()[0].focus();
move('ArrowUp', 0);
move('ArrowDown', 1);
move('ArrowDown', 2);
move('End', 6);
move('ArrowUp', 5); // Previous hunk.
move('Home', 0);
move('End', 0, { ctrlKey: true });
move('ArrowDown', 0, { isComposing: true });
click('Split');
assert.ok(new ReviewView(new Element(), { rerender() {} }).split);
assert.equal(rows().length, 7);
rows()[0].focus();
move('ArrowDown', 1);
move('ArrowRight', 2);
move('ArrowDown', 3);
move('ArrowUp', 2); // Keep the new side through a single-sided line.
move('ArrowLeft', 1);
move('ArrowRight', 2);
document.activeElement.click();
assert.ok(document.activeElement instanceof HTMLTextAreaElement);
document.activeElement.press('Escape');
assert.equal(document.activeElement, rows()[2]);
move('End', 6);
move('ArrowDown', 6);
move('Home', 0);
assert.equal(rows()[0].classList.contains('context'), false);
assert.equal(rows()[0].children.length, 4);
assert.equal(rows()[0].children[3]['aria-hidden'], 'true');
function through(last, options) {
  const end = root.all().find(n => n['aria-label'] === 'Last line');
  assert.deepEqual(end.children.map(o => Number(o.textContent)), options);
  end.value = String(last);
  end.selectedIndex = options.indexOf(last);
  end.dispatchEvent(new Event('change'));
}
line('after').input('Review both');
const extend = index => rows()[index].dispatchEvent(Object.assign(new Event('click'), {shiftKey:true}));
extend(4);
assert.equal(document.activeElement.value, 'Review both');
assert.equal(view.entries()[0].code, 'after\nextra\nlast');
extend(6);
assert.equal(view.entries().length, 1, 'cannot extend a draft into the next hunk');
extend(5);
assert.equal(view.entries()[0].end, 5, 'cannot cross to the removed side');
assert.equal(view.entries().length, 1);
through(4, [3, 4, 5]);
assert.deepEqual(rows().map((n, i) => n.dataset.marked ? i : -1).filter(i => i >= 0), [2, 3]);
const editor = root.all().find(n => n instanceof HTMLTextAreaElement);
assert.ok(root.all().indexOf(editor) > root.all().indexOf(rows()[3]), 'keep the whole range above its editor');
assert.ok(root.all().indexOf(editor) < root.all().indexOf(rows()[4]));
wide.matches = false;
wide.dispatchEvent(new Event('change'));
assert.ok(!find('Split'));
assert.equal(rows()[0].children.length, 3);
assert.equal(line('after').value, 'Review both');
click('Ask');
click('Add to review');
wide.matches = true;
wide.dispatchEvent(new Event('change'));
assert.equal(find('Split')['aria-pressed'], 'true');
rows()[1].click();
document.activeElement.input('Local only');
through(4, [3, 4, 5]);
click('Note');
click('Save note');
const saved = loadComments(11);
assert.equal(saved[1].code, 'before\nlast');
assert.match(composeMessage(saved), /a:3-4\n +Lines:\n    after\n    extra/);
assert.doesNotMatch(composeMessage(saved), /Local only|before/);
assert.match(composeMessage([{ ...saved[1], intent: 'ask' }]), /a:3-4 \(old\)/);
lines[3].content = 'different';
open(11);
assert.ok(find('Earlier diff · line 3-4'));
assert.ok(find('after\nextra'));
console.log('Split layout, stable anchors and line ranges passed');

// Reply stays on the historical excerpt even if the worktree now differs.
const original = view.send(view.openComments());
finish();
await original;
click('Reply');
assert.ok(find('Reply · line 3-4'));
assert.equal(find('Ask')['aria-checked'], 'true');
document.activeElement.input('Does it still work?');
click('Add to review');
const [reply] = view.openComments();
assert.equal(reply.replyTo, saved[0].id);
assert.equal(reply.code, 'after\nextra');
assert.match(composeMessage([reply]), /Follow-up on the earlier review/);
assert.doesNotMatch(composeMessage([reply]), /Local only|different/);
assert.equal(loadComments(11)[0].state, 'sent');

// Keep navigation anchored in the original queue, including after resolving
// the current request or moving to a file with no remaining preview.
const sentRequest = { ...saved[0], state: 'sent' };
const requests = [
  { ...sentRequest, id:'a' }, { ...saved[1], id:'private' }, { ...reply, id:'unsent' },
  { ...sentRequest, id:'b', path:'b', anchor:'t:1:0:0', line:1, end:1, code:'two' },
  { ...sentRequest, id:'old', resolved:true },
  { ...sentRequest, id:'c', path:'missing.py' },
];
storage.set('bonsai.review.12', JSON.stringify(requests));
open(12);
assert.ok(find('3 unresolved'));
line('different').input('Keep this draft');
const step = (direction, expected) => {
  assert.ok(view.stepRequest(direction));
  assert.equal(document.activeElement.dataset.reviewFocus, 'comment:' + expected);
  assert.equal(document.activeElement.dataset.selected, 'true');
  assert.equal(root.all().filter(n => n.className === 'comment-row' && n['aria-current'] === 'true').length, 1);
  assert.equal(root.dataset.pane, 'diff');
};
step(-1, 'c');
assert.ok(find('3 of 3 unresolved'));
assert.ok(find('missing.py'));
step(1, 'a');
assert.equal(line('different').value, 'Keep this draft');
click('Comments & report');
root.all().find(n => n['aria-label'] === 'Next unresolved request').click();
assert.equal(view.path, 'b');
assert.equal(root.dataset.pane, 'diff');
assert.ok(find('2 of 3 unresolved'));
click('Resolve');
step(1, 'c');
step(-1, 'a');
step(1, 'c');
assert.equal(view.current.drafts.size, 1);
open(13);
assert.equal(view.stepRequest(-1), false);
assert.equal(view.selectedId, null);
console.log('Unresolved requests, cross-file navigation and edit comparisons passed');

items.splice(0, items.length, { kind: 'tool', key: 'folders', diff: {
  ...file('src/calc.py', 'sum'), additional_files: [file('tests/calc.py', 'test')],
} });
open(14);
const byLabel = label => root.all().find(n => (n['aria-label'] ?? n['aria-description']) === label);
const search = () => byLabel('Filter changed files by path');
const typeFilter = value => {
  search().value = value;
  search().dispatchEvent(new Event('input'));
};
const pressFilter = (key, isComposing = false) => search().dispatchEvent(
  Object.assign(new Event('keydown', { cancelable: true }), { key, isComposing }));
assert.ok(find('src/') && find('tests/'));
click('Viewed');
assert.ok(find('1 of 2 viewed'));
assert.equal(find('Viewed')['aria-pressed'], 'true');
assert.ok(byLabel('src/calc.py, viewed'));
line('sum').input('Half-written comment');
Object.assign(view.diffBody, { clientHeight: 420, scrollTop: 265 });
click('Files');
view.diffBody.clientHeight = 0;
view.diffBody.scrollTop = 0;
const navigateFiles = (key, flags = {}) => {
  const button = document.activeElement;
  const source = button === search() ? button : button.parentElement.parentElement;
  const event = new Event('keydown', { cancelable: true });
  Object.defineProperty(event, 'target', { value:button });
  source.dispatchEvent(Object.assign(event, {key, ...flags}));
  return document.activeElement;
};
typeFilter('calc');
search().focus();
assert.equal(navigateFiles('ArrowUp', { isComposing:true }), search());
assert.equal(navigateFiles('ArrowDown', { shiftKey:true }), search());
assert.equal(navigateFiles('ArrowDown').dataset.reviewFocus, 'file:src/calc.py');
assert.equal(navigateFiles('ArrowDown').dataset.reviewFocus, 'file:tests/calc.py');
assert.equal(view.path, 'src/calc.py', 'focus alone never opens another file');
navigateFiles('ArrowUp');
assert.equal(navigateFiles('ArrowUp'), search());
typeFilter('tests');
assert.equal(navigateFiles('ArrowUp').dataset.reviewFocus, 'file:tests/calc.py');
assert.equal(navigateFiles('ArrowUp'), search(), 'filtered files are skipped');
typeFilter('not found');
assert.equal(navigateFiles('ArrowDown'), search());
assert.equal(find('No matching files.').hidden, false);
pressFilter('Enter');
assert.equal(root.dataset.pane, 'files');
pressFilter('Escape');
assert.equal(search().value, '');
typeFilter('TESTS/calc');
pressFilter('Enter', true);
assert.equal(view.path, 'src/calc.py');
pressFilter('Enter');
assert.equal(view.path, 'tests/calc.py');
assert.equal(root.dataset.pane, 'diff');
assert.equal(document.activeElement, view.diffBody);
assert.equal(view.diffBody.scrollTop, 0);
assert.equal(search().value, 'TESTS/calc');
assert.equal(view.stepFile(1), false);
assert.equal(byLabel('Next file').disabled, true);
pressFilter('Escape');
assert.equal(byLabel('Next file').disabled, false);
assert.equal(find('Viewed')['aria-pressed'], 'false');
click('Viewed');
byLabel('Next file').click();
assert.equal(view.path, 'src/calc.py');
assert.equal(view.diffBody.scrollTop, 265);
assert.equal(document.activeElement, view.diffBody);
assert.equal(line('sum').value, 'Half-written comment');
assert.ok(find('2 of 2 viewed'));
byLabel('Previous file').click();
assert.equal(view.path, 'tests/calc.py');
const scrollDiff = (scrollTop, body = view.diffBody) => {
  Object.assign(body, { clientHeight: 420, scrollTop });
  body.dispatchEvent(new Event('scroll'));
};
scrollDiff(182);
items[0] = structuredClone(items[0]);
open(14);
assert.equal(view.path, 'tests/calc.py', 'return from chat to the last file');
assert.equal(view.diffBody.scrollTop, 182);
assert.ok(find('2 of 2 viewed'), 'equivalent snapshots preserve progress');
items[0].diff.additional_files[0] = file('tests/calc.py', 'new test');
render();
assert.equal(view.diffBody.scrollTop, 0, 'a revised diff starts at the top');
assert.equal(find('Viewed')['aria-pressed'], 'false', 'same counts, different content');
assert.ok(byLabel('src/calc.py, 1 open comment, viewed'), 'a sibling edit preserves the draft and viewed state');
scrollDiff(94);
open(15);
assert.ok(find('0 of 2 viewed'));
assert.equal(view.path, 'src/calc.py');
assert.equal(view.diffBody.scrollTop, 0);
open(14);
assert.ok(find('1 of 2 viewed'));
assert.equal(view.path, 'tests/calc.py');
assert.equal(view.diffBody.scrollTop, 94);
view.open(14, 'src/calc.py');
render();
assert.equal(view.path, 'src/calc.py', 'an explicit link overrides the remembered file');
assert.equal(view.diffBody.scrollTop, 265);
click('Viewed');
assert.ok(find('0 of 2 viewed'));
click('Viewed');
items[0].diff = file('tests/calc.py', 'only');
open(14);
assert.equal(view.path, 'tests/calc.py', 'fall back when the remembered file disappears');
assert.equal(view.diffBody.scrollTop, 0);
assert.ok(find('0 of 1 viewed'));
assert.equal(view.stepFile(1), false);
assert.ok(!search());
open(3);
previews.at(-1)({ ...preview('first'), omitted: [{ path: 'image.png' }] });
await Promise.resolve();
click('Viewed');
assert.ok(find('1 of 1 viewed'), 'files without text previews are excluded');
typeFilter('image');
assert.equal(find('No matching files.').hidden, true);
pressFilter('Enter');
assert.equal(view.path, 'c');
open(3);
previews.at(-1)(preview('second'));
await Promise.resolve();
assert.ok(find('0 of 1 viewed'), 'worktree preview changed under the same key');
const twoFiles = () => ({ files: [file('a', 'one'), file('c', 'second')], merge: { status: 'clean' } });
open(3);
previews.at(-1)(twoFiles());
await Promise.resolve();
view.selectFile('c');
scrollDiff(207);
open(15);
open(3);
previews.at(-1)(twoFiles());
await Promise.resolve();
assert.equal(view.path, 'c', 'wait for the worktree preview before choosing a fallback');
assert.equal(view.diffBody.scrollTop, 207);
console.log('File filtering, keyboard navigation and per-revision progress passed');

// A recent page without edits is not an empty change set. Keep the keyboard
// in Files while loading, on retry and after the last page disappears.
{
  const session = { id: 33, items: [], offset: 101, paging: '' };
  const draw = () => view.render(session, 'Long chat');
  view.open(session.id);
  draw();
  assert.ok(find('No changes in loaded messages.'));
  assert.ok(!find('No files changed'));
  click('Files');
  find('Show earlier messages (101 more)').focus();
  session.paging = 'loading';
  draw();
  assert.ok(find('Loading…').disabled);
  assert.equal(document.activeElement, byLabel('Changed files'));
  session.paging = 'failed';
  draw();
  assert.equal(document.activeElement, find('Retry loading earlier messages'));
  session.paging = '';
  session.offset = 1;
  session.items.push({ kind: 'tool', key: 'middle', diff: file('middle.py', 'middle') });
  draw();
  assert.equal(view.path, 'middle.py');
  assert.equal(document.activeElement, find('Show earlier messages (1 more)'));
  session.offset = 0;
  session.items.unshift({ kind: 'tool', key: 'first', diff: file('first.py', 'first') });
  draw();
  assert.equal(document.activeElement, byLabel('Changed files'));
  assert.equal(view.path, 'middle.py', 'loading earlier files preserves the selection');
  assert.ok(byLabel('first.py'));
  assert.ok(!find('Show earlier messages (1 more)'));
}

// Reconnects can reuse an edit key, file and line counts. A changed second
// line must still detach the original range and leave the first line usable.
const revision = content => ({ kind: 'tool', key: 'same', diff: {
  path: 'a', added_lines: 2, hunks: [{ lines: [
    {kind:'added', new_line:1, content:'first'}, {kind:'added', new_line:2, content},
  ] }],
} });
items.splice(0, items.length, revision('old'));
open(16);
line('first').input('Keep the old range');
const last = byLabel('Last line');
last.selectedIndex = 1;
last.value = '2';
last.dispatchEvent(new Event('change'));
items[0] = revision('new');
render();
assert.ok(find('+ new') && !find('+ old'), 'refresh an unviewed file even when counts are unchanged');
assert.ok(find('first\nold'));
assert.equal(line('first').value, '');
document.activeElement.input('Current code');
const currentEditor = document.activeElement;
items[0] = structuredClone(items[0]);
render();
assert.equal(root.contains(currentEditor), true, 'identical refreshes keep the editor');
assert.equal(line('first').value, 'Current code');
assert.equal(view.current.drafts.size, 2);
items[0] = revision('old');
render();
assert.ok(find('+ old') && !find('+ new'));
view.showComment(view.entries().find(entry => entry.end === 2));
assert.equal(document.activeElement.value, 'Keep the old range');
document.activeElement.parentElement.all().find(n => n.textContent === 'Cancel').click();
assert.equal(line('first').value, 'Current code');
items[0] = {kind:'tool', key:'same', diff:file('b', 'first')};
view.selectFile('b');
assert.equal(line('first').value, '', 'recycled anchors on another file cannot steal drafts');
assert.equal(view.current.drafts.size, 2);
console.log('Refreshed diffs and overlapping draft locations passed');

// A chat preview can be live, then part of an execution group, then paged
// back into a new snapshot. The same code may also recur in another edit.
{
  const { emptySession, applyEvent, applySnapshot, prependTranscript } = await import(`${dir}/store.js`);
  const { previewComment } = await import(`${dir}/view.js`);
  const activity = start => ({
    id: 'reused:1', name: 'write', arguments: 'private tool arguments',
    timing: start == null ? null : { started_at_ms: start },
    diff: { ...file('other.py', 'other'), additional_files: [file('calc.py', 'same')] },
  });
  const group = (...tools) => ({type: 'execution_group', data: { tools }});
  const snapshot = (...transcript) => applySnapshot(emptySession(34), { transcript });
  const live = emptySession(34);
  const change = activity(100);
  applyEvent(live, {kind: 'tool_started', ...change});
  applyEvent(live, {kind: 'tool_result', id: change.id, result: {
    status: 'succeeded', content: {type: 'edit', diff: change.diff},
  }});
  const preview = session => {
    const item = session.items.find(i => i.diff);
    const button = renderEditPreview(item.diff.additional_files[0], item.key, 1).all().find(n => n.dataset.reviewPath);
    return previewComment(button, session.items);
  };
  const source = preview(live);
  let current = live;
  const view = new ReviewView(root, { rerender: () => draw(current) });
  const draw = session => {
    current = session;
    view.render(current, 'Reconnected');
  };
  view.open(34, source.path);
  view.startComment(source.path, source.anchor, source.lines);
  draw(live);
  document.activeElement.input('Only this edit');
  const refreshed = snapshot({type:'user_message', data:{text:'earlier'}}, group(activity(100)));
  draw(refreshed);
  assert.equal(line('same').value, 'Only this edit', 'Review resumes the editor from chat');
  click('Note');
  click('Save note');
  const [note] = loadComments(34);
  assert.equal(note.anchor, source.anchor);
  assert.doesNotMatch(storage.get('bonsai.review.34'), /private tool arguments/);
  click('Viewed');
  scrollDiff(98, view.diffBody);
  const recent = snapshot(group({ ...activity(200), diff: file('recent.py', 'recent') }));
  recent.offset = 1;
  draw(recent);
  assert.ok(find('0 of 1 viewed'), 'a missing file is not counted');
  assert.ok(find('Earlier diff · line 1'));
  scrollDiff(0, view.diffBody);
  prependTranscript(recent, [group(activity(100))], 0);
  draw(recent);
  assert.ok(find('1 of 3 viewed'));
  assert.equal(find('Viewed')['aria-pressed'], 'true');
  assert.equal(view.diffBody.scrollTop, 98, 'an unloaded excerpt cannot replace the saved scroll offset');
  const paged = snapshot(group(activity(200)));
  draw(paged);
  assert.ok(find('Earlier diff · line 1'), 'a reused ID and identical text are insufficient');
  assert.equal(find('Viewed')['aria-pressed'], 'false');
  prependTranscript(paged, [group(activity(100))], 0);
  draw(paged);
  assert.ok(!find('Earlier diff · line 1'));
  const all = root.all();
  assert.ok(all.indexOf(find('Only this edit')) < all.indexOf(find('Edit 2 of 2')));
  assert.equal(preview(paged).anchor, source.anchor);
  click('Viewed');
  draw(snapshot(group(activity(100), activity(200))));
  assert.equal(find('Viewed')['aria-pressed'], 'true', 'the same revisions keep their progress');
  draw(snapshot(group(activity(100), activity(100))));
  assert.ok(find('Earlier diff · line 1'), 'duplicate invocation identities must not guess');
  for (const start of [null, 100]) {
    const pair = () => snapshot(group(activity(start), activity(start)));
    assert.notEqual(preview(pair()).anchor, preview(pair()).anchor, 'ambiguous fallback is local to the snapshot');
  }
}
console.log('Live, reconnected and paged review anchors passed');

// Opening an older result in chat must select both its own edit and its
// evidence, even when a later run edits the same path or changes nothing.
{
  const { renderCompletion, reportVerification } = await import(`${dir}/view.js`);
  const selected = { kind: 'completion', key: 'middle', report: {
    status: 'completed', changed_files: [{path:'b'}, {path:'generated.txt'}],
    verification: {status:'failed', checks:[{status:'failed', command:'test b'}]},
    authorization: {decisions:2, allowed:1, denied:1, user_approved:1},
    review: {status:'completed'}, caveats:['Check the generated file'],
  }};
  const latest = {kind:'completion', key:'end', report:{status:'completed',changed_files:[]}};
  const before = {kind:'tool', key:'before', diff:file('b','before')};
  const edit = {kind:'tool', key:'this-run', diff:file('b','changed')};
  const after = {kind:'tool', key:'after', diff:file('b','after')};
  const history = {id: 44, items: [before, {kind:'user',key:'start'}, edit, selected, after, latest]};
  const draw = () => views.render(history, null, false);
  const button = renderCompletion(selected, reportVerification(selected.report))
    .all().find(n => n.textContent === 'Review changes');
  state.session = history;
  views.openReview(null, button);
  assert.ok(find('Recorded edits'));
  assert.ok(find('Selected run'));
  assert.equal(document.activeElement, find('Edit 2 of 3'));
  for (const label of ['2 files changed', 'generated.txt', 'Verification failed', 'test b',
    'Permissions · 1 allowed · 1 denied · 1 by you', 'Self-review · completed', 'Check the generated file']) {
    assert.ok(find(label), label);
  }
  assert.ok(!find('No edits recorded'));
  // A script changed this one: the list names it although there is no diff.
  assert.ok(find('by command'), 'files without a diff are listed');
  assert.ok(root.all().some(n => n.classList.contains('omitted') && /generated\.txt/.test(n.title)));
  const disclosures = () => root.all().filter(n => n.classList.contains('reply-checks'));
  assert.equal(disclosures().length, 2);
  for (const details of disclosures()) details.open = true;
  click('Viewed');
  assert.ok(disclosures().every(details => details.open), 'tracking progress keeps both report sections open');
  history.items.unshift({kind:'user', key:'earlier'});
  draw();
  assert.ok(find('Selected run'), 'paging preserves the chosen run');
  history.items = structuredClone(history.items);
  draw();
  assert.ok(find('Last finished run'), 'reused row keys cannot select a new report');
  assert.ok(find('No edits recorded'));
  assert.ok(!find('Verification failed'));
  history.items = [selected, after, latest];
  history.offset = 1;
  views.openReview(null, button);
  assert.ok(find('See Files for earlier messages.'));
  assert.ok(!find('by command'), 'the diff may be in an earlier message');
  assert.ok(!find('+ after'), 'the later edit must not impersonate the unloaded one');
  history.offset = 0;
  history.items.unshift(edit);
  draw();
  assert.equal(document.activeElement, find('Edit 1 of 2'));
  const next = {kind:'tool', key:'second-file', diff:file('generated.txt','written after b')};
  history.items = [{kind:'user',key:'start'}, edit, next, selected];
  views.openReview(null, button);
  assert.ok(find('1 of 2'), 'a run opens at its first file, not at its last edit');
  history.items = [{kind:'user',key:'start'}, selected];
  views.openReview(null, button);
  assert.ok(root.all().some(n => /^A command changed these files/.test(n.textContent)));
  for (const kind of ['user', 'retried', 'completion']) {
    history.items = [before, {kind,key:'boundary'}, selected, after, latest];
    views.openReview(null, button);
    assert.ok(find('No diff for this run.'), kind);
    assert.ok(find('generated.txt'));
  }
  views.openReview(null);
  assert.ok(find('Last finished run'));
  assert.ok(find('No edits recorded'));
  let destination;
  const isolated = new ReviewView(root, {
    chat: key => { destination = key; },
    preview: async () => ({files: [file('unrelated','first'), file('generated.txt','shell edit')]}),
    rerender: () => isolated.render(history, 'Worktree', {worktree:{id:'w'}}),
  });
  isolated.open(history.id, null, null, selected);
  isolated.actions.rerender();
  await Promise.resolve();
  assert.ok(find('Worktree changes'));
  assert.equal(isolated.path, 'generated.txt', 'a run can change a file without emitting an inline diff');
  click('View in chat');
  assert.equal(destination, selected.key);
  state.session = session;
}
console.log('Run-specific reports, edit links, and session-wide navigation passed');

// The main checkout can change while a reviewer reads the comparison.
{
  const fix = {...sentComment, id:'guard', batch:'guard', anchor:'worktree:a:0:0', resolved:false, accepted:false};
  storage.set('bonsai.review.88', JSON.stringify([fix]));
  const text = composeMessage([fix]);
  const session = {id:88, state:'idle', items:[
    {kind:'user', key:'request', text},
    {kind:'tool', key:'fix', diff:file('a','new')},
    {kind:'completion', key:'done', report:{status:'completed'}},
  ]};
  const pending = [];
  const rerender = () => guard.render(session, 'Guard', {id:88, worktree:{id:'w'}});
  const guard = new ReviewView(root, {
    rerender,
    preview: () => new Promise((resolve, reject) => pending.push({resolve, reject})),
  });
  const openGuard = () => {
    guard.open(88, 'a', 'comment:guard');
    rerender();
  };
  const finishCheck = async (conflicts = []) => {
    pending.shift().resolve({files:[file('a','new')], merge:{status:conflicts.length ? 'conflicts' : 'clean', conflicts}});
    await Promise.resolve();
  };
  const accepted = () => loadComments(88)[0].accepted;
  const old = guard.requests(88).get(text)[0];
  openGuard();
  old.toggle(true);
  guard.requests(88, true).get(text)[0].toggle(true);
  assert.ok(!accepted(), 'chat cannot bypass the check');
  inspect();
  assert.ok(find('Accept fix').disabled);
  await finishCheck();
  assert.ok(root.all().find(n => n.className === 'compare-edits').open, 'initial check keeps the comparison open');
  click('Accept fix');
  assert.ok(!accepted());
  assert.ok(find('Accept fix').disabled);
  await finishCheck(['a']);
  assert.ok(find('Accept fix').disabled && !accepted());
  assert.ok(byLabel('a, Conflicts with the checkout, 1 open comment'));
  assert.ok(find('Conflicts with the checkout'));
  click('Recheck merge');
  await finishCheck(['b']);
  assert.ok(find('Apply without commit').disabled, 'a different file blocks the merge only');
  click('Accept fix');
  pending.shift().reject(new Error('offline'));
  await Promise.resolve();
  assert.ok(!accepted() && find('Could not check the merge'));
  click('Recheck merge');
  await finishCheck();
  click('Accept fix');
  openGuard();
  await finishCheck();
  assert.ok(!accepted(), 'ignore superseded checks');
  await finishCheck();
  inspect();
  click('Accept fix');
  await finishCheck();
  assert.ok(accepted());
  click('Reopen');
  assert.ok(!accepted());
  assert.ok(!find('Accept fix'), 'reopening a decision requires a fresh inspection');
  assert.equal(pending.length, 0);
}
console.log('Worktree conflict checks and recovery passed');

// Conflicts are decided in a dialog that outlives a reload of the session.
{
  const page = document.body = new Element();
  const inPage = text => page.all().find(node => node.textContent === text);
  const settle = async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); };
  const part = (project, agent) => ({ project, base: 'before\n', agent, masked: false });
  const lines = { path: 'a', kind: 'lines', parts: [part('ours\n', 'theirs\n')] };
  const image = agent => ({ path: 'logo.png', kind: 'versions', project: [], agent: [{ path: 'logo.png', bytes: agent, text: null, masked: false }] });
  const sets = [{ revision: 'r1', conflicts: [lines, image(9)] }, { revision: 'r2', conflicts: [lines, image(10)] }];
  const sent = [];
  let merge = { status: 'conflicts', conflicts: ['a', 'logo.png'] };
  const rerender = () => settling.render({ id: 90, items: [] }, 'Settling', { id: 90, worktree: { id: 'w' } });
  const settling = new ReviewView(root, {
    rerender,
    preview: async () => ({ files: [file('a', 'new')], merge }),
    flashHint: assert.fail,
    conflicts: {
      load: async () => sets.shift(),
      settle: async (id, request) => {
        sent.push([id, request]);
        if (sent.length === 1) throw { code: 'changes_moved' };
        merge = { status: 'clean', conflicts: [] };
      },
    },
  });
  settling.open(90);
  rerender();
  await settle();
  click('Resolve conflicts…');
  await settle();
  assert.ok(inPage('Apply to worktree').disabled, 'every conflict needs a choice first');
  assert.ok(inPage('Ask agent to resolve'));
  const pick = (n, choice) => page.all().filter(node => node.dataset.choice === choice)[n].click();
  pick(0, 'both');
  assert.ok(inPage('Ask agent for the rest'));
  pick(1, 'agent');
  inPage('Apply to worktree').click();
  await settle();
  assert.deepEqual(sent[0], [90, { revision: 'r1', choices: { a: ['both'], 'logo.png': ['agent'] } }]);
  assert.ok(inPage('The files changed. Look again.'));
  assert.ok(inPage('Apply to worktree').disabled, 'the changed conflict is open again');
  pick(1, 'project');
  inPage('Apply to worktree').click();
  await settle();
  assert.deepEqual(sent[1][1], { revision: 'r2', choices: { a: ['both'], 'logo.png': ['project'] } });
  assert.ok(!inPage('Apply to worktree'), 'it closes when everything is applied');
  assert.ok(!find('Resolve conflicts…'), 'and the merge is checked again');
  delete document.body;
}
console.log('Conflict choices passed');

// Never present a stored run's checks as the state of the files about to be committed.
{
  const previous = {kind:'completion', key:'previous', report:{status:'completed',changed_files:[{path:'a'}],
    verification_evidence:{freshness:'fresh'},
    verification:{status:'passed',checks:[{status:'passed',command:'test a',exit_code:0,tool_call_id:'shell'}]}}};
  const session = {id:92,state:'idle',items:[
    {kind:'tool', key:'edit', diff:file('a','recorded')},
    {kind:'tool', key:'test', id:'shell', name:'bash', args:'{"command":"test a"}',
      content:{type:'command',stdout:'OK',exit_code:0}}, previous,
  ]};
  const list = {source:'checkout', revision:'same', files:[{path:'a',kind:'added',owned:true}],
    message:'add a', suggested_branch:'a', branch:'main', check_summary:'0/2 passed · outdated'};
  let summary = {id:92};
  const draw = () => review.render(session, 'Changes', summary);
  const review = new ReviewView(root, {rerender:draw, preview:async () => null, finish:{load:async () => list},
    checks:() => Object.assign(new Element('button'), {textContent:'Run again'})});
  const show = async selected => {
    review.open(session.id, null, null, selected);
    draw();
    await new Promise(resolve => setTimeout(resolve));
  };
  await show();
  const now = 'Current files · 0/2 passed · outdated';
  const finish = () => root.querySelector('.review-finish');
  assert.ok(find(now) && finish().contains(find(now)));
  assert.ok(!finish().contains(find('Verified')));
  assert.ok(find('Last finished run').parentElement.contains(find('Verified')));
  assert.ok(find('Run again'));
  session.items.push({kind:'completion',key:'end',report:{status:'completed',changed_files:[]}});
  await show(previous);
  assert.ok(finish().contains(find(now)));
  assert.ok(find('Selected run').parentElement.contains(find('Verified')));
  assert.equal(find('View output').dataset.checkTarget, 'test');
  summary = {id:92, worktree:{id:'r2', combined:true, checks:{status:'failed'}}};
  await show(previous);
  assert.ok(!find(now) && !find('Run again'));
  assert.ok(finish().contains(find('Combined result')) && finish().contains(find('Verification failed')));
  assert.ok(find('Selected run').parentElement.contains(find('Verified')));
}

// The last run's checks stay on screen through committing and the push step.
{
  const settle = () => new Promise(resolve => setTimeout(resolve));
  const work = {id:89, state:'idle', items:[
    {kind:'tool', key:'edit', diff:file('a','new')},
    {kind:'completion', key:'done', report:{status:'completed', verification:{status:'passed', checks:[{status:'passed', command:'test a'}]}}},
  ]};
  let summary = {id:89};
  const rerender = () => finishing.render(work, 'Finishing', summary);
  const list = {source:'checkout', revision:'r', branch:'main', files:[{path:'a',added:1,removed:0,kind:'modified',owned:true}],
    message:'fix: a', suggested_branch:'fix/a', blocked:null, builds_on:[]};
  const saved = {commit:'0123456789ab', branch:'fix/a', tip:'0123456789ab'};
  let committed = false;
  const actions = { rerender, preview: async () => null, finish: {
    load: async () => committed ? { ...list, files: [], last_commit: saved } : list,
    commit: async () => { committed = true; return { ...saved, files:1 }; },
    destination: async () => ({revision:'p', commit:saved.commit, branch:'fix/a', remote:'origin', url:'https://example.com/x.git', repository:'ada/x', base:'main',
      commits:['fix: a'], commit_count:1, pull_request:null, title:'fix: a', body:'', blocked:null}),
    publish: async () => assert.fail('nothing was confirmed'),
  } };
  let finishing = new ReviewView(root, actions);
  const checks = () => root.all().filter(node => node.className === 'merge-verification').length;
  finishing.open(89);
  rerender();
  await settle();
  assert.equal(checks(), 1);
  click('Commit and open PR…');
  await settle();
  await settle();
  assert.ok(find('Push and open draft PR'));
  assert.equal(checks(), 1);

  // Reload on a clean checkout. The direct Finish shortcut and a
  // dismissed preview both lead back to the saved branch action.
  finishing = new ReviewView(root, actions);
  finishing.open(89);
  finishing.showFinish();
  rerender();
  await settle();
  assert.equal(document.activeElement.dataset.reviewFocus, 'finish:ask');
  document.activeElement.click();
  await settle();
  const cancel = find('Not now');
  assert.ok(cancel && !cancel.disabled);
  cancel.focus();
  cancel.click();
  assert.equal(document.activeElement.dataset.reviewFocus, 'finish:ask');
  assert.ok(root.contains(document.activeElement));

  // A combined result shows the checks that ran on it, not those of the run.
  const passed = {status:'passed', freshness:'fresh', total:2, passed:2};
  summary = {id:89, worktree:{id:'r1', combined:true, checks:passed}};
  rerender();
  await settle();
  const [evidence] = root.all().filter(node => node.className === 'merge-verification');
  const said = evidence.all().filter(node => node.children?.length === 0 || node.className?.startsWith('verification')).map(node => node.textContent);
  assert.ok(said.includes('Combined result') && said.includes('Verified'), said.join('|'));
}
console.log('Checks beside commit and push passed');

// Use a fresh page for the leave guard. Earlier scenarios intentionally
// leave editors open in other sessions.
{
  globalThis.window = new EventTarget();
  function canLeave() {
    const event = new Event('beforeunload', {cancelable:true});
    Object.defineProperty(event, 'returnValue', {writable:true});
    return window.dispatchEvent(event);
  }
  const { ChatDrafts } = await import(`${dir}/chat.js`);
  const input = {value:'Separate chat draft'};
  const drafts = new ChatDrafts(input, {ids:() => []});
  let selected, sends = 0, acknowledge, hint;
  const draw = () => editor.render({id:selected, items:[{kind:'tool', key:'t', diff:file('a','line')}]}, 'Drafts');
  const editor = new ReviewView(root, {
    rerender:draw,
    flashHint: text => { hint = text; },
    send: () => new Promise(resolve => { sends++; acknowledge = resolve; }),
  });
  const select = id => { selected = id; editor.open(id); draw(); };
  select(90);
  const comment = line('line');
  comment.input('   ');
  assert.ok(canLeave());
  comment.input('Keep this private');
  assert.ok(!canLeave());
  select(91);
  assert.ok(!canLeave(), 'the unsaved editor in 90 still matters');
  line('line').input('Please fix');
  click('Add to review');
  assert.ok(!canLeave());
  select(90);
  drafts.capture(90);
  click('Note');
  click('Save note');
  assert.ok(!canLeave(), 'saving a review cannot clear the chat guard');
  input.value = '';
  drafts.capture(90);
  assert.ok(canLeave());
  click('Edit');
  assert.ok(canLeave(), 'unchanged saved note');
  document.activeElement.input('Modified');
  assert.ok(!canLeave());
  document.activeElement.input('Keep this private');
  assert.ok(canLeave());
  click('Fix');
  assert.ok(!canLeave(), 'intent changed');
  click('Cancel');
  assert.ok(canLeave());

  const write = localStorage.setItem;
  const reject = () => { throw new Error('Storage unavailable'); };
  localStorage.setItem = reject;
  click('Edit');
  document.activeElement.input('Unsaved note');
  click('Save note');
  assert.ok(!canLeave() && find('Retry save'));
  assert.match(hint, /not saved/);
  assert.ok(!hint.includes('Unsaved note'));
  assert.equal(loadComments(90)[0].text, 'Keep this private');
  click('Retry save');
  assert.ok(find('Retry save'));
  select(91);
  assert.ok(!find('Retry save'));
  const sending = editor.send(editor.openComments());
  select(90);
  acknowledge({run_id:'sent-once'});
  await sending;
  assert.ok(find('Unsaved note'));
  localStorage.setItem = write;
  click('Retry save');
  assert.equal(loadComments(90)[0].text, 'Unsaved note');
  assert.ok(!canLeave(), 'the late receipt in 91 is still unsaved');
  select(91);
  click('Retry save');
  assert.equal(sends, 1, 'saving a receipt never resends the request');
  assert.equal(loadComments(91)[0].runId, 'sent-once');
  assert.ok(canLeave());

  // A chat-only decision made before opening Review also survives a switch.
  const chatOnly = new ReviewView(root, {rerender() {}});
  const text = composeMessage(loadComments(91));
  localStorage.setItem = reject;
  chatOnly.requests(91).get(text)[0].toggle(false);
  chatOnly.requests(90);
  assert.ok(chatOnly.requests(91).get(text)[0].resolved);
  assert.ok(!canLeave());
  localStorage.setItem = write;
  chatOnly.open(91);
  chatOnly.render({id:91, items:[]}, 'Retry');
  click('Retry save');
  assert.ok(loadComments(91)[0].resolved && canLeave());
}
console.log('Unsaved reviews, independent chat drafts and local save recovery passed');

// A fresh origin has no local comments. The session snapshots, live events,
// and older pages carry the same author-facing message and selection.
{
  const { applySnapshot, emptySession, applyEvent, prependTranscript } = await import(`${dir}/store.js`);
  const comment = {
    id: 'a0000000-0000-4000-8000-000000000001', path: 'a', anchor: 't:0:0:0', line: 1,
    removed: false, code: 'one', text: 'Does this work?', state: 'sent', intent: 'ask',
    runId: 'original', batch: 'original', readOnly: true, scoped: false,
  };
  const text = 'Read-only review questions\n\n1. a:1\nDoes this work?\none';
  const data = { text, review: [comment] };
  const entry = { type: 'user_message', data };
  const replay = new ReviewView(new Element(), { rerender() {} });
  const session = applySnapshot(emptySession(101), {transcript: [entry]});
  const first = replay.requests(101, false, session).get(text);
  assert.equal(first[0].id, comment.id);
  assert.equal(first[0].location, 'a:1');
  assert.equal(first[0].readOnly, true);
  assert.deepEqual(loadComments(101), [], 'reading a review needs no local write');
  replay.open(101, 'a', 'comment:' + comment.id);
  replay.render({id: 101, items: [...items, ...session.items]}, 'Reloaded');
  assert.equal(replay.current.comments.length, 1);
  assert.equal(replay.current.comments[0].anchor, 't:0:0:0');
  first[0].toggle(false);
  const reopened = applySnapshot(emptySession(101), {transcript: [structuredClone(entry)]});
  assert.equal(replay.requests(101, false, reopened).get(text)[0].resolved, true);
  assert.equal(replay.current.comments.length, 1);
  const earlier = emptySession(102);
  prependTranscript(earlier, [structuredClone(entry)], 0);
  assert.equal(replay.requests(102, false, earlier).get(text)[0].id, comment.id);
  const live = emptySession(103);
  applyEvent(live, {kind: 'user_message', ...structuredClone(data)});
  assert.equal(replay.requests(103, false, live).get(text)[0].id, comment.id);
  const plain = applySnapshot(emptySession(104), {transcript: [{type:'user_message',data:{text}}]});
  assert.equal(replay.requests(104, false, plain).size, 0, 'matching prose is not a review receipt');
}
console.log('Sent review links survive fresh origins, paging and live delivery');

// Next unviewed retains a filter and cannot leave its visible change set.
{
  const host = new Element();
  const session = { id: 501, items: [{ kind: 'tool', key: 'files', diff: {
    ...file('a/one.rs', 'one'), additional_files: [file('b/two.rs', 'two'), file('c/three.rs', 'three')],
  } }] };
  const paint = () => filtered.render(session, 'Filtered review');
  const filtered = new ReviewView(host, { rerender: paint });
  filtered.open(session.id);
  paint();
  const search = () => host.all().find(n => n.dataset.reviewFocus === 'filter');
  const next = () => host.all().find(n => n.textContent === 'Next unviewed →');
  search().value = 'o';
  search().dispatchEvent(new Event('input'));
  assert.equal(filtered.stepFile(-1), true);
  assert.equal(filtered.path, 'b/two.rs');
  assert.equal(filtered.stepFile(1), true);
  assert.equal(filtered.path, 'a/one.rs');
  assert.equal(search().value, 'o');
  search().value = 'b/';
  search().dispatchEvent(new Event('input'));
  next().click();
  assert.equal(filtered.path, 'b/two.rs');
  assert.equal(search().value, 'b/');
  assert.equal(next().disabled, true, 'the current file is not its own next file');
  search().value = '';
  search().dispatchEvent(new Event('input'));
  assert.equal(next().disabled, false);
}
console.log('Next unviewed preserves filters and disables empty navigation');

// Both the palette and the canvas save through these session views. A
// missing response can follow a committed write. Refresh the outline once
// without writing again or treating an unconfirmed revision as saved.
{
  const calls = [];
  const error = new Error('receipt unavailable');
  const state = {session:{id:5}, savedPlansGeneration:0, savedPlans:[], api:{
    async savePlan() { calls.push('save'); throw error; },
    async savedPlans() { calls.push('list'); return {plans:[{id:7,title:'Latest plan'}]}; },
  }};
  const dom = {review:new Element(), pullRequest:new Element(), plan:new Element(), library:new Element(), planSection:new Element()};
  const views = createSessionViews({state,dom,schedule(){},chat:{ensureLive:async()=>true}});
  await assert.rejects(views.saveCurrentPlan(5, 1), e=>e===error);
  await new Promise(setImmediate);
  assert.deepEqual(calls, ['save','list']);
  assert.deepEqual(state.savedPlans, [{id:7,title:'Latest plan'}]);
}

// When a newer reply had no checks, the earlier result is still selectable.
{
  const done = {kind:'completion',key:'test',report:{status:'completed',changed_files:[],
    verification:{status:'passed',checks:[{name:'unit',status:'passed',command:'go test ./...'}]},
    verification_evidence:{freshness:'fresh'}}};
  const latest = {kind:'completion',key:'plain',report:{status:'completed',changed_files:[]}};
  const history = {id: 472, items: [{kind:'user',text:'More'}], offset:2};
  let chat;
  const draw = () => panel.render(history,'History');
  const panel = new ReviewView(root,{rerender:draw, close(){}, chat:key => { chat = key; }});
  panel.open(history.id);
  draw();
  assert.ok(!find('No finished runs.'));
  assert.ok(find('Open Files to load earlier runs.'));
  assert.ok(find('Show earlier messages (2 more)'));
  history.offset = 0;
  history.items.unshift(done);
  history.items.push(latest);
  draw();
  const picker = () => root.all().find(n => n['aria-label'] === 'Finished runs');
  assert.equal(picker().children.length, 2);
  assert.match(picker().children[1].textContent, /passed/);
  assert.ok(!find('go test ./...'));
  picker().selectedIndex = 1;
  picker().dispatchEvent(new Event('change'));
  assert.ok(find('Selected run') && find('go test ./...'));
  assert.equal(document.activeElement, picker());
  click('View in chat');
  assert.equal(chat,'test');
  history.items.push({kind:'completion',key:'later',report:{status:'completed',changed_files:[{path:'app.go'}]}});
  draw();
  assert.ok(find('Time unknown · Files changed since'));
  assert.equal(picker().children.length,3);
  assert.equal(picker().selectedIndex,2);
  history.items = structuredClone(history.items);
  draw();
  assert.ok(!find('go test ./...'), 'a replacement snapshot cannot retain the previous selection');
}
