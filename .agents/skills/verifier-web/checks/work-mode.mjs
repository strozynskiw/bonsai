import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));

class Element extends EventTarget {
  children = [];
  hidden = true;
  constructor(tag) { super(); this.tag = tag; }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  setAttribute(name, value) { this[name] = value; }
  click() { this.onclick?.(); this.dispatchEvent(new Event('click')); }
}
globalThis.document = { createElement: tag => new Element(tag) };
const { createWorkMode, WORK_MODES } = await import(`${dir}/work-mode.js`);

const nodes = {};
const $ = id => nodes[id] ??= new Element('div');
const hints = [], calls = [];
let refuse = null, locked = false;
const state = {
  session: { id: 7, items: [] }, sessions: [{ id: 7, work_mode: 'full' }, { id: 8, work_mode: 'tiny' }],
  settings: false, library: false, readOnly: false,
  api: { async setWorkMode(id, work_mode) {
    calls.push([id, work_mode]);
    if (refuse) throw { code: refuse };
    return { session_id: id, work_mode };
  } },
};
const view = createWorkMode({ $, state, refresh: async () => {}, hint: text => hints.push(text), blocked: () => locked });
const row = $('work-mode-row'), badge = $('work-mode');
const buttons = () => row.children[1].children;
const settled = () => new Promise(done => setTimeout(done));

// Full is the ordinary case, so the header stays quiet.
view.render();
assert.ok(!row.hidden && badge.hidden);
assert.deepEqual(buttons().map(b => b.textContent), WORK_MODES.map(([, label]) => label));
assert.deepEqual(buttons().map(b => b['aria-pressed']), ['true', 'false', 'false', 'false']);

buttons()[2].click();
await settled();
assert.deepEqual(calls, [[7, 'tiny']]);
assert.ok(!badge.hidden);
assert.equal(badge.textContent, 'Tiny');
assert.match(hints.at(-1), /Tiny mode · 4 tools/);

// Choosing the current mode again sends nothing.
buttons()[2].click();
await settled();
assert.equal(calls.length, 1);

// A refusal keeps the mode and says why.
refuse = 'session_busy';
buttons()[0].click();
await settled();
assert.equal(badge.textContent, 'Tiny');
assert.match(hints.at(-1), /Wait for the run to finish/);

locked = true;
view.render();
assert.ok(buttons().every(b => b.disabled));
state.settings = true;
view.render();
assert.ok(row.hidden && badge.hidden);
console.log('work mode checks passed');
