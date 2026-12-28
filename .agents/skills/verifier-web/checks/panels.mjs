import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { panelState, createPanels } = await import(`${dir}/panels.js`);
const consoleView = { surface: 'console', sessionId: 7 };
const phone = { sessions: true, context: true };
const desktop = { sessions: false, context: false };
const initial = panelState(null, consoleView, phone);
assert.equal(initial.sessions, true);
assert.equal(initial.context, true);
assert.equal(initial.active, null);
const reading = { ...initial, active: 'context' };
assert.equal(panelState(reading, consoleView, phone).active, 'context', 'live renders keep the drawer and its draft in place');
assert.equal(panelState(reading, { ...consoleView, sessionId: 8 }, phone).active, null, 'a context drawer cannot carry over to another session');
assert.equal(panelState(reading, consoleView, desktop).active, 'context', 'the same context drawer survives resizing');
for (const surface of ['review', 'plan', 'settings', 'plans']) {
  const next = panelState(reading, { ...consoleView, surface }, phone);
  const meter = surface === 'review' || surface === 'plan';
  assert.equal(next.chat, false, `${surface} has no docked chat tools`);
  assert.equal(next.context, meter, 'Only session views expose the context meter');
  const opened = { ...next, active: 'context' };
  assert.equal(panelState(opened, { ...consoleView, surface }, phone).active, meter ? 'context' : null);
  assert.equal(next.sessions, true, 'session navigation remains available');
  assert.equal(next.active, null, 'navigation closes the old drawer');
}
for (const surface of ['connect', 'home']) {
  const next = panelState({ ...initial, active: 'sessions' }, { surface, sessionId: null }, phone);
  assert.equal(next.sessions, surface === 'home');
  assert.equal(next.context, false);
  assert.equal(next.active, null, 'the connection and board have no hidden modal navigation');
}
const tablet = panelState(reading, consoleView, { sessions: false, context: true });
assert.equal(tablet.sessions, false);
assert.equal(tablet.active, 'context');
assert.equal(panelState(initial, { surface: 'console', sessionId: null }, phone).context, false);
assert.equal(panelState({ ...initial, active: 'invalid' }, consoleView, phone).active, null);
assert.equal(panelState({ ...initial, active: 'constructor' }, consoleView, phone).active, null);
// Focus is a window preference. Only a chat with space for an inline
// sidebar applies it. Drawers still follow session and surface changes.
const focusView = { ...consoleView, focused: true };
const focus = panelState(null, focusView, desktop);
assert.deepEqual([focus.canFocus, focus.focused, focus.sessions, focus.context], [true, true, true, true]);
const inDrawer = { ...focus, active: 'context' };
assert.equal(panelState(inDrawer, focusView, desktop).active, 'context');
assert.equal(panelState(inDrawer, consoleView, desktop).active, null);
assert.equal(panelState(inDrawer, { ...focusView, sessionId: 8 }, desktop).active, null);
const tiny = panelState(inDrawer, focusView, phone);
assert.deepEqual([tiny.canFocus, tiny.focused, tiny.sessions, tiny.context], [false, false, true, true]);
assert.equal(tiny.active, 'context');
assert.equal(panelState(tiny, focusView, desktop).focused, true);
for (const surface of ['home', 'connect', 'settings', 'plans', 'review', 'plan']) {
  const hidden = panelState(inDrawer, { ...focusView, surface }, desktop);
  assert.deepEqual([hidden.canFocus, hidden.focused, hidden.sessions, hidden.chat, hidden.active],
    [false, false, false, false, null], 'the wide sidebar stays inline on every page');
}

// A resize updates MediaQueryList.matches synchronously. Its change event
// can arrive after the user has already opened a panel in the new layout.
const wide = Object.assign(new EventTarget(), { matches: false });
globalThis.window = {matchMedia: query => query.includes('1160') ? wide : new EventTarget()};
globalThis.document = Object.assign(new EventTarget(), { createComment: () => ({ replaceWith() {} }) });
const button = () => Object.assign(new EventTarget(), {
  setAttribute() {}, getClientRects: () => [1], focus() {},
});
const dialog = Object.assign(new EventTarget(), {
  dataset: {}, show() { this.mode = 'side'; }, showModal() { this.mode = 'modal'; }, close() { this.mode = null; },
});
const panels = createPanels({
  dialog, title: button(), host: {append() {}}, close: button(), layout: button(),
  panels: {context: {before() {}}}, buttons: {sessions: button(), context: button()},
  shell: {classList: {toggle() {}, add() {}, remove() {}}},
});
panels.sync(consoleView);
for (const docked of [true, false]) {
  wide.matches = docked;
  panels.open('context');
  wide.dispatchEvent(new Event('change'));
  assert.equal(dialog.mode, docked ? 'side' : 'modal', 'a delayed resize closed a new panel');
  wide.matches = !docked;
  wide.dispatchEvent(new Event('change'));
  assert.equal(dialog.mode, null, 'a context panel from the old layout must close');
}
console.log('responsive panel checks passed');
