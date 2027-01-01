import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
globalThis.document ??= { createElement: () => ({}), addEventListener() {} };
globalThis.window ??= globalThis;
const { createRename } = await import(`${dir}/rename.js`);

const nodes = {};
let focused = null;
const $ = id => nodes[id] ??= { id, hidden: id === 'session-rename', value: '', focus() { focused = id; }, select() { this.selected = true; } };
const hints = [], calls = [];
let refuse = null;
const state = {
  session: { id: 7 }, sessions: [{ id: 7, title: 'Agent title' }, { id: 8, title: 'Other' }],
  settings: false, library: false, readOnly: false,
  api: { async renameSession(id, title) {
    calls.push([id, title]);
    if (refuse) throw { code: refuse };
    return { session_id: id, title };
  } },
};
const view = createRename({ $, state, refresh: async () => {}, hint: text => hints.push(text), schedule() {} });
const field = $('session-rename'), title = $('session-title');
const key = name => field.onkeydown({ key: name, preventDefault() {}, stopPropagation() {} });
const settled = () => new Promise(done => setTimeout(done));

// The field opens on the current title, ready to type over.
view.render();
$('rename-open').onclick();
assert.ok(title.hidden && !field.hidden && field.selected);
assert.equal(field.value, 'Agent title');
assert.equal(focused, 'session-rename');

// Enter saves once, even though hiding the field also blurs it.
field.value = '  My   parser ';
key('Enter');
field.onblur();
await settled();
assert.deepEqual(calls, [[7, 'My parser']]);
assert.equal(state.sessions[0].title, 'My parser');
assert.ok(!title.hidden && field.hidden);

// Escape, an empty title and an unchanged title send nothing.
view.start();
field.value = 'Dropped';
key('Escape');
assert.equal(focused, 'chat-menu-open');
field.onblur();
for (const value of ['', 'My parser']) {
  view.start();
  field.value = value;
  field.onblur();
}
await settled();
assert.equal(calls.length, 1);

// Leaving the field saves. A refusal keeps the title and says why.
refuse = 'invalid_title';
view.start();
field.value = 'Bad';
field.onblur();
await settled();
assert.equal(state.sessions[0].title, 'My parser');
assert.match(hints.at(-1), /1 to 80 characters/);

// Opening another chat closes the field without touching either title.
view.start();
field.value = 'For chat 7';
state.session = { id: 8 };
view.render();
field.onblur();
await settled();
assert.equal(calls.length, 2);
assert.ok(field.hidden);

state.readOnly = true;
view.render();
view.start();
assert.ok(field.hidden, 'a read-only page cannot rename');
