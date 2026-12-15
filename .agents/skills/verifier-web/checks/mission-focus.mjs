import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { missionFocus } = await import(`${dir}/mission.js`);
const body = {};
globalThis.document = { body, activeElement: body };
let focused;
const node = (name, classes = []) => ({
  name, dataset: { sessionId: '4' }, classList: { contains: cls => classes.includes(cls) },
  focus: () => { focused = name; document.activeElement = name; },
  scrollIntoView() {},
});
const active = node('old card');
active.closest = () => ({ dataset: { sessionId: '4' } });
const fallback = node('filter');
fallback.closest = () => null;
let candidates = [], inside = true;
const root = node('mission');
root.contains = () => inside;
root.querySelectorAll = () => candidates;
root.querySelector = () => candidates[0];
const bookmark = () => {
  document.activeElement = active;
  active.isConnected = true;
  const restore = missionFocus(root, fallback);
  active.isConnected = false;
  document.activeElement = body;
  focused = null;
  return restore;
};

// A board card can become an inbox group. Never put focus on Allow or Deny.
const prompt = node('prompt group', ['prompt']);
prompt.querySelector = assert.fail;
candidates = [prompt];
bookmark()();
assert.equal(focused, 'prompt group');
const card = node('new board card');
card.querySelector = selector => { assert.equal(selector, '.card-open'); return node('open session'); };
candidates = [card];
bookmark()();
assert.equal(focused, 'open session');
// Disappearing results and collapsed history leave a usable navigation point.
candidates = [];
bookmark()();
assert.equal(focused, 'filter');
fallback.closest = () => ({});
bookmark()();
assert.equal(focused, 'mission', 'the filter is hidden when the last agent disappears');
fallback.closest = () => null;
active.classList = { contains: cls => cls === 'show-older' };
active.closest = () => null;
bookmark()();
assert.equal(focused, 'filter', 'the history toggle can disappear too');
// Do not take focus from another control or from a still-mounted card.
const restore = bookmark();
document.activeElement = 'composer';
restore();
assert.equal(focused, null);
document.activeElement = body;
active.isConnected = true;
restore();
assert.equal(focused, null);
inside = false;
document.activeElement = active;
assert.equal(missionFocus(root, fallback), undefined);
console.log('mission focus checks passed');
