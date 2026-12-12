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
assert.deepEqual(sections(), ['Running', 'Needs you', 'Paused · blocked', 'Done']);
view.more.focus();
view.more.dispatchEvent(new Event('click'));
assert.equal(view.more['aria-expanded'], 'true');
assert.equal(document.activeElement, view.more);
view.more.dispatchEvent(new Event('click'));
assert.equal(view.more['aria-expanded'], 'false');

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
assert.deepEqual(sections(), ['Needs you', 'Running', 'Recent']);
view.filter.typeValue('tests');
assert.deepEqual(sections(), ['Needs you']);
view.filter.press('Escape');
assert.equal(view.filter.value, '');
view.filter.press('ArrowDown');
assert.equal(document.activeElement, view.cards[0]);
document.activeElement.press('ArrowDown');
assert.equal(document.activeElement, view.cards[1]);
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
console.log('mission view checks passed');
