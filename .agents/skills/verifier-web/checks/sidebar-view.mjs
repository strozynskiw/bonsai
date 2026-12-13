import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { SessionSidebar } = await import(`${dir}/sidebar.js`);

class Element {
  value = '';
  dataset = {};
  children = [];
  append(...nodes) { this.children.push(...nodes); }
  contains(node) { return node === this || this.children.some(n => n.contains(node)); }
  replaceChildren(...nodes) {
    if (this.contains(document.activeElement) && this !== document.activeElement) document.activeElement = null;
    this.children = nodes;
  }
  addEventListener(name, fn) { this[name] = fn; }
  setAttribute(name, value) { this[name] = value; }
  focus() { document.activeElement = this; }
  scrollIntoView() { this.scrolled = true; }
}
globalThis.document = { createElement: () => new Element(), activeElement: null };
const prefs = new Map([['bonsai.briefs', '{"4":"Change docs"}']]);
globalThis.localStorage = { getItem: key => prefs.get(key), setItem: (key, value) => prefs.set(key, value) };
const project = new Element(), sessions = new Element(), filter = new Element();
const opened = [];
const build = () => new SessionSidebar({ project, sessions, filter }, id => opened.push(id));
const sidebar = build();
const all = Array.from({length:12}, (_,index) => ({id: index + 1, title:'Chat ' + (index + 1)}));
all[7].working = true;
all[8].pending_interactions = 1;
all[10].model = 'local/coder';
all[11].goal_objective = 'Migrate files';
const queue = [{id:10, text:'Review database', state:'held'}];
const workspace = {name:'Orchard', path:'/src/orchard'};
const render = (items = all) => sidebar.render(items, queue, workspace, 6, null, 60000);
const visible = () => [...sidebar.rows.keys()];
const search = query => { filter.value = query; filter.input(); };
const key = (key, target = filter, flags = {}) => {
  (target === filter ? filter : sessions).keydown({key, target, preventDefault() {}, ...flags});
};
render();
assert.deepEqual(visible(), [1,2,3,6,8,9,10]);
assert.equal(project.title, workspace.path);
assert.equal(sidebar.more.textContent, 'Show 5 older');
assert.equal(sidebar.rows.get(6)['aria-current'], 'true');
assert.equal(sidebar.rows.get(10).children.at(-1).textContent, 'held');
const showDrafts = () => sidebar.render(all, queue, workspace, 6, null, 60000, new Set([5,9,10]));
showDrafts();
assert.deepEqual(visible(), [1,2,3,5,6,8,9,10], 'keep older drafts in sight');
const row = sidebar.rows.get(5);
showDrafts();
assert.equal(sidebar.rows.get(5), row, 'typing does not redraw the sidebar');
search('Draft');
assert.deepEqual(visible(), [5,9,10]);
for (const id of visible()) assert.equal(sidebar.rows.get(id).children.at(-1).children[0].textContent, 'Draft');
assert.equal(sidebar.rows.get(9).children.at(-1).textContent, '1 approval');
assert.equal(sidebar.rows.get(10).children.at(-1).textContent, 'held');
render();
assert.deepEqual(visible(), [], 'sending or clearing removes draft matches');
search('');
sidebar.more.click();
assert.equal(document.activeElement, sidebar.rows.get(4));
assert.equal(sidebar.more.textContent, 'Hide older');
sidebar.more.click();
assert.equal(document.activeElement, sidebar.more);
sidebar.step(3, 1);
assert.deepEqual(opened, [4]);
assert.ok(sidebar.rows.get(4).scrolled);
sidebar.step(9, 1);
assert.deepEqual(opened, [4,10]);
sidebar.step(12, 1);
assert.equal(opened.length, 2, 'do not reopen the last chat');

project.click();
assert.equal(sessions.hidden, true);
assert.equal(project.children.at(-1).textContent, '12');
for (const [q, id] of [['  #1 ',1], ['change docs',4], ['CODER',11], ['database',10], ['migrate',12]]) {
  search(q);
  assert.equal(sessions.hidden, false);
  assert.deepEqual(visible(), [id]);
}
search('orchard');
assert.equal(visible().length, 12);
search('#999');
key('Enter');
assert.equal(opened.length, 2);
assert.equal(sessions.children[0].role, 'status');
search('chat 1');
assert.deepEqual(visible(), [1,10,11,12]);
key('Enter', filter, { isComposing:true });
key('Enter', filter, { repeat:true });
key('ArrowDown');
assert.equal(document.activeElement, sidebar.rows.get(1));
key('ArrowDown', document.activeElement);
assert.equal(document.activeElement, sidebar.rows.get(10));
render([...all].reverse());
assert.equal(document.activeElement, sidebar.rows.get(10), 'a refresh preserves focus by id');
key('Escape', document.activeElement);
assert.equal(document.activeElement, filter);
assert.equal(filter.value, '');
assert.equal(sessions.hidden, true, 'clearing search restores the collapsed workspace');
search('#12');
key('Enter');
assert.deepEqual(opened, [4,10,12]);
search('');
const restored = new SessionSidebar({ project:new Element(), sessions:new Element(), filter:new Element() }, assert.fail);
restored.render(all, queue, workspace, 6, null);
assert.equal(restored.list.hidden, true);
