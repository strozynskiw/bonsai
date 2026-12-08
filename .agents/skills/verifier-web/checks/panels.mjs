import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { panelState } = await import(`${dir}/panels.js`);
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
assert.equal(panelState(reading, consoleView, desktop).active, null, 'resizing restores the inline panel');
for (const surface of ['review', 'plan', 'settings', 'plans']) {
  const next = panelState(reading, { ...consoleView, surface }, phone);
  assert.equal(next.context, false, `${surface} has no console context drawer`);
  assert.equal(next.sessions, true, 'session navigation remains available');
  assert.equal(next.active, null, 'navigation closes the old drawer');
}
for (const surface of ['connect', 'home']) {
  const next = panelState({ ...initial, active: 'sessions' }, { surface, sessionId: null }, phone);
  assert.equal(next.sessions, false);
  assert.equal(next.context, false);
  assert.equal(next.active, null, 'the connection and board have no hidden modal navigation');
}
const tablet = panelState(reading, consoleView, { sessions: false, context: true });
assert.equal(tablet.sessions, false);
assert.equal(tablet.active, 'context');
assert.equal(panelState(initial, { surface: 'console', sessionId: null }, phone).context, false);
assert.equal(panelState({ ...initial, active: 'invalid' }, consoleView, phone).active, null);
assert.equal(panelState({ ...initial, active: 'constructor' }, consoleView, phone).active, null);
console.log('responsive panel checks passed');
