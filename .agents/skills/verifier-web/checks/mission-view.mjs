import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { MissionView } = await import(`${dir}/mission.js`);
const { InboxState, InboxView } = await import(`${dir}/inbox.js`);

class Element extends EventTarget {
  value = '';
  dataset = {};
  children = [];
  classList = { toggle() {} };
  setAttribute(name, value) { this[name] = value; }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  get options() { return this.children.flatMap(node => node.children.length ? node.children : [node]); }
  focus() { document.activeElement = this; }
  click() { this.dispatchEvent(new Event('click')); }
  blur() { document.activeElement = null; }
  typeValue(value) {
    this.value = value;
    this.dispatchEvent(new Event('input'));
  }
  press(key, flags = {}) {
    this.dispatchEvent(Object.assign(new Event('keydown', { cancelable: true }), { key, ...flags }));
  }
}
globalThis.document = { createElement: () => new Element(), activeElement: null };
const phone = { matches: false, addEventListener() {} };
globalThis.window = { matchMedia: () => phone };

const now = Date.now();
const sessions = [
  { id: 1, title: 'Update docs', updated_at_ms: now },
  { id: 2, title: 'Fix tests', updated_at_ms: now, pending_interactions: 1 },
  { id: 3, title: 'Archive', updated_at_ms: 0 },
];
const launches = [];
const opened = [];
let finish;
const view = new MissionView(new Element(), {
  rerender: () => view.render(sessions, [], now),
  open: id => opened.push(id),
  spawn: text => new Promise(resolve => { launches.push(text); finish = resolve; }),
});
view.setLimit(3);
view.setAutonomy({ levels: [{id:'ask'}] });
view.render(sessions, [], now);
const sections = () => view.board.children.map(node => node['aria-label']);
assert.deepEqual(sections(), ['Done']);
view.more.focus();
view.more.dispatchEvent(new Event('click'));
assert.equal(view.more['aria-expanded'], 'true');
assert.equal(document.activeElement, view.more);
view.more.dispatchEvent(new Event('click'));
assert.equal(view.more['aria-expanded'], 'false');
view.more.focus();
view.render(sessions.slice(0, 2), [], now);
assert.equal(document.activeElement, view.filter, 'disappearing history controls restore navigation focus');
view.render(sessions, [], now);

view.filter.typeValue('archive');
assert.deepEqual(sections(), ['Done']);
assert.match(view.capacity.textContent, /^1 of 3/);
phone.matches = true;
view.render(sessions, [], now);
assert.deepEqual(sections(), ['Recent']);
view.filter.typeValue('missing');
assert.equal(view.board.children[0].role, 'status');
view.clear.dispatchEvent(new Event('click'));
assert.equal(document.activeElement, view.filter);
assert.deepEqual(sections(), ['Recent']);
view.filter.typeValue('tests');
assert.deepEqual(sections(), [undefined]);
view.filter.press('Escape');
assert.equal(view.filter.value, '');
view.filter.press('ArrowDown');
assert.equal(document.activeElement, view.cards[0]);
document.activeElement.press('ArrowDown');
assert.equal(document.activeElement, view.cards[0]);
document.activeElement.press('Escape');
assert.equal(document.activeElement, view.filter);
view.filter.typeValue('#3');
view.filter.press('Enter', {isComposing:true});
view.filter.press('Enter', {repeat:true});
view.filter.press('Enter');
assert.deepEqual(opened, [3]);
view.filter.typeValue('nothing matches');
view.filter.press('Enter');
assert.deepEqual(opened, [3]);
view.filter.press('Escape');
view.filter.press('Escape');
assert.equal(document.activeElement, null);

// Never collapse the rail while a fetch is incomplete or failed.
const inbox = new InboxView(view.inboxRoot, { retry: () => {} });
const state = new InboxState();
const refresh = () => inbox.render([], state.status(sessions));
refresh();
assert.equal(view.inboxRoot.hidden, false);
state.failList();
refresh();
assert.equal(view.inboxRoot.hidden, false);
assert.equal(inbox.retry.hidden, false);
state.begin([]);
inbox.render([], state.status([]));
assert.equal(view.inboxRoot.hidden, true);
state.begin(sessions);
refresh();
assert.equal(view.inboxRoot.hidden, false);

// Sending a blank task or committing an IME candidate cannot start work.
// Text edited while a launch is awaiting admission belongs to the next task.
view.focus();
view.text.typeValue('   ');
assert.equal(view.start.disabled, true);
view.text.typeValue('new task');
assert.equal(view.start.disabled, false);
view.text.press('Enter', { ctrlKey: true, isComposing: true });
assert.deepEqual(launches, []);
view.text.press('Enter', { ctrlKey: true });
view.text.typeValue('next task');
view.text.press('Enter', { metaKey: true });
assert.deepEqual(launches, ['new task']);
finish(true);
await Promise.resolve();
assert.equal(view.text.value, 'next task');
assert.equal(view.spawnPanel.open, true);
view.text.press('Enter', { metaKey: true });
finish(true);
await Promise.resolve();
assert.deepEqual(launches, ['new task', 'next task']);
assert.equal(view.text.value, '');
assert.equal(view.start.disabled, true);
assert.equal(view.spawnPanel.open, false);

// The closed settings disclosure follows catalog refreshes without losing an
// explicit model choice. Losing approval metadata disables launch immediately.
const models = {
  default: { provider_id: 'mock', model: 'default-model' },
  groups: [{ provider_id: 'mock', label: 'Mock', models: ['default-model', 'chosen-model'] }],
};
view.setModels(models);
assert.match(view.selectionSummary.textContent, /default-model/);
assert.match(view.selectionSummary.textContent, /Ask approvals/);
view.model.value = JSON.stringify(['mock', 'chosen-model']);
view.describeLaunch();
assert.match(view.selectionSummary.textContent, /chosen-model/);
view.setModels({ ...models, default: { provider_id: 'mock', model: 'new-default' } });
assert.match(view.selectionSummary.textContent, /chosen-model/);
view.model.value = '';
view.describeLaunch();
assert.match(view.selectionSummary.textContent, /new-default/);
view.text.typeValue('Check settings');
assert.equal(view.start.disabled, false);
view.setAutonomy({ levels: [] });
assert.equal(view.start.disabled, true);
assert.match(view.selectionSummary.textContent, /Approvals unavailable/);
view.setAutonomy({ levels: [{ id: 'ask' }] });
assert.equal(view.start.disabled, false);
assert.match(view.selectionSummary.textContent, /Ask approvals/);
view.setModels(null);
assert.match(view.selectionSummary.textContent, /Default model/);
view.filter.value = '';
phone.matches = false;
view.render([{ id: 8, updated_at_ms: now, completion_status: 'completed', worktree: { id: 'ready' } }], [], now);
assert.equal(view.board.children[0].className, 'column review-next', 'the lane must not inherit full-screen Review layout');
console.log('mission view checks passed');
