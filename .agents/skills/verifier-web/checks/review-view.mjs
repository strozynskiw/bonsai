import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { ReviewView, composeMessage, loadComments } = await import(`${dir}/review.js`);

class Element extends EventTarget {
  children = [];
  get childElementCount() { return this.children.length; }
  dataset = {};
  classList = { contains: name => this.className?.split(' ').includes(name) };
  setAttribute(name, value) { this[name] = value; }
  append(...nodes) { this.children.push(...nodes.filter(node => node instanceof Element)); }
  replaceChildren(...nodes) { this.children = nodes; }
  all() { return [this, ...this.children.flatMap(child => child.all())]; }
  contains(node) { return this.all().includes(node); }
  querySelectorAll(selector) {
    const field = selector === '[data-review-focus]' ? 'reviewFocus' : 'paneName';
    return this.all().filter(node => node.dataset[field]);
  }
  getClientRects() { return [{}]; }
  focus() { document.activeElement = this; }
  scrollIntoView() {}
  click() { if (!this.disabled) this.dispatchEvent(new Event('click')); }
}
globalThis.HTMLTextAreaElement = class extends Element {
  setSelectionRange(start, end) { this.selectionStart = start; this.selectionEnd = end; }
  input(value) { this.value = value; this.dispatchEvent(new Event('input')); }
  press(key, flags = {}) {
    this.dispatchEvent(Object.assign(new Event('keydown', { cancelable: true }), { key, ...flags }));
  }
};
globalThis.document = {
  activeElement: null, addEventListener() {},
  createElement: tag => tag === 'textarea' ? new HTMLTextAreaElement() : new Element(),
};
const storage = new Map();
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
const messages = [];
const previews = [];
let id, locked = false, finish;
const render = () => view.render({ id, items }, 'Review session', id === 3 ? { id, worktree: { id: 'w' } } : null, { locked });
const view = new ReviewView(root, {
  rerender: render,
  send: text => new Promise(resolve => { messages.push(text); finish = resolve; }),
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
line('one').input('Why?');
click('Ask');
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
root.all().find(node => node.classList.contains('comment-row') && node.contains(find('Continue editing'))).click();
assert.equal(document.activeElement.value, 'Why?');
assert.equal(find('Ask')['aria-checked'], 'true');
document.activeElement.press('Enter', { ctrlKey: true, isComposing: true });
assert.equal(view.openComments().length, 0);
document.activeElement.press('Enter', { ctrlKey: true });
assert.equal(view.openComments().length, 1);
assert.doesNotMatch(composeMessage(loadComments(1), { id, title: 'test' }), /private/);
click('Edit');
assert.equal(view.openComments().length, 0, 'exclude originals while editing');
document.activeElement.input('discard');
document.activeElement.press('Escape');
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
assert.equal(find('Send now').disabled, true);
await view.send(view.openComments());
assert.equal(messages.length, 0);
locked = false;
render();
const sending = view.send(view.openComments());
await view.send(view.openComments());
assert.equal(messages.length, 1);
assert.match(messages[0], /Revised/);
assert.doesNotMatch(messages[0], /private/);
open(2);
assert.equal(line('one').value, 'Other');
finish();
await sending;
assert.deepEqual(loadComments(1).map(c => c.state), ['note', 'sent']);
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
// Sending from stored history resumes that agent, and only that agent.
const { createSessionViews } = await import(`${dir}/session-views.js`);
const session = { id: 8, items };
const sent = [];
const state = { session, sessions: [], api: { message: async id => { sent.push(id); } } };
const dom = { review: root, plan: new Element(), library: new Element(), planSection: new Element() };
let resume;
const views = createSessionViews({
  state, dom, goHome() {},
  schedule: () => views.render(state.session, null, false),
  chat: { rewindBlocked: () => false, ensureLive: () => new Promise(resolve => { resume = resolve; }) },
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
console.log('Review navigation, editing, privacy, resume and async isolation passed');
