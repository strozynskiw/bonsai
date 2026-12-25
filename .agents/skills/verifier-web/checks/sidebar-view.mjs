import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { SessionSidebar } = await import(`${dir}/sidebar.js`);

class Element {
  value = '';
  dataset = {};
  children = [];
  append(...nodes) { this.children.push(...nodes); }
  contains(node) { return node === this || this.children.some(n => n.contains?.(node)); }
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
assert.deepEqual(visible(), [1,2,3,4,5,6,7,8,9,10], 'waiting and queued chats stay past the limit');
assert.equal(project.title, workspace.path);
assert.equal(sidebar.more.textContent, 'Show 2 older');
assert.equal(sidebar.rows.get(6)['aria-current'], 'true');
assert.equal(sidebar.rows.get(10).children.at(-1).textContent, 'held');
sidebar.render(all, queue, workspace, 12, null, 60000);
assert.deepEqual(visible(), [1,2,3,4,5,6,7,8,9,10,12], 'keep the selected chat in sight');
const showDrafts = () => sidebar.render(all, queue, workspace, 6, null, 60000, new Set([9,10,11]));
showDrafts();
assert.deepEqual(visible(), [1,2,3,4,5,6,7,8,9,10,11], 'keep older drafts in sight');
const row = sidebar.rows.get(11);
showDrafts();
assert.equal(sidebar.rows.get(11), row, 'typing does not redraw the sidebar');
search('Draft');
assert.deepEqual(visible(), [9,10,11]);
for (const id of visible()) assert.equal(sidebar.rows.get(id).children.at(-1).children[0].textContent, 'Draft');
assert.equal(sidebar.rows.get(9).children.at(-1).textContent, 'approval');
assert.equal(sidebar.rows.get(10).children.at(-1).textContent, 'held');
render();
assert.deepEqual(visible(), [], 'sending or clearing removes draft matches');
search('');
sidebar.more.click();
assert.equal(document.activeElement, sidebar.rows.get(11));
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
assert.deepEqual(project.children.map(n => n.textContent), ['Orchard'], 'collapsed projects keep one uncluttered label');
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
assert.equal(sessions.children[0]['aria-live'], 'polite');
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

// Scope and search share one result set, including keyboard stepping. The live
// selected session supersedes stale list metadata without discarding its draft.
const changed=[];
const scoped=new SessionSidebar({project:new Element(),sessions:new Element(),filter:new Element()}, id=>opened.push(id),scope=>changed.push(scope));
scoped.render(all,queue,workspace,8,{running:true,pending:[{kind:'permission'}]},60000,new Set([5]));
scoped.setScope('needs');
assert.deepEqual(scoped.ids,[8,9]);
scoped.project.click();assert.equal(scoped.list.hidden,true);
scoped.navigate({key:'ArrowDown',target:scoped.filter,preventDefault(){}});
assert.equal(scoped.list.hidden,false);assert.equal(document.activeElement,scoped.rows.get(8));
scoped.filter.value='chat 8';scoped.search();assert.deepEqual(scoped.ids,[8]);
scoped.setScope('running');assert.deepEqual(scoped.ids,[]);
scoped.filter.value='';scoped.search();assert.deepEqual(scoped.ids,[],'waiting work is not Running');
scoped.render(all,queue,workspace,8,{running:true,pending:[]},60000,new Set([5]));
assert.deepEqual(scoped.ids,[8]);
scoped.navigate({key:'Enter',target:scoped.filter,preventDefault(){}});
assert.equal(opened.at(-1),8);
scoped.setScope('all');assert.ok(scoped.rows.has(5),'changing scope does not lose drafts');
assert.deepEqual(changed,['needs','running','all']);
const controls=new Element();
const buttons=['all','needs','running'].map(scope=>{const b=new Element();b.dataset.scope=scope;return b;});
controls.querySelectorAll=()=>buttons;
const controlled=new SessionSidebar({project:new Element(),sessions:new Element(),filter:new Element(),sessionScopes:controls},assert.fail);
controlled.render(all,queue,workspace,6,null,60000);
buttons[1].click();assert.equal(controlled.scope,'needs');assert.deepEqual(controlled.ids,[9]);
assert.equal(buttons[1]['aria-pressed'],'true');assert.equal(buttons[0]['aria-pressed'],'false');
new SessionSidebar({project:new Element(),sessions:new Element(),filter:new Element(),sessionScopes:controls,scopesEnabled:false},assert.fail);
assert.equal(controls.hidden,true,'older desktop bridges cannot offer a local-only peer filter');

// Text from inside a chat finds it, a moment after typing stops.
{
  const asked = [], answers = [];
  const shown = [];
  const input = new Element(), rows = new Element();
  const messages = new SessionSidebar({ project: new Element(), sessions: rows, filter: input,
    searchChats: (query, signal) => { asked.push({ query, signal }); return new Promise((resolve, reject) => answers.push({ resolve, reject })); },
  }, (id, match) => shown.push([id, match]));
  messages.render([{ id: 1, title: 'Fix dates' }, { id: 2, title: 'Other' }], [], workspace, null, null, 60000);
  const type = query => { input.value = query; input.input(); };
  const settle = ms => new Promise(resolve => setTimeout(resolve, ms));
  const listed = () => [...messages.rows.keys()];
  type('d'); type('#2'); await settle(260);
  assert.equal(asked.length, 0, 'one letter and a chat number stay local');
  type('dat'); type('dates');
  assert.deepEqual(listed(), [1], 'titles match at once');
  await settle(260);
  assert.deepEqual(asked.map(a => a.query), ['dates']);
  type('lifetime');
  assert.equal(asked[0].signal.aborted, true);
  assert.equal(rows.children[0].textContent, 'Searching messages…');
  answers[0].resolve({ matches: [{ session_id: 1, match: 'dates', before: '', after: '' }] });
  await settle(260);
  assert.deepEqual(listed(), [], 'an old answer is not a result for the new text');
  const match = { session_id: 2, position: 4, before: 'the ', match: 'lifetime', after: ' of it' };
  answers[1].resolve({ matches: [match, { session_id: 99, match: 'lifetime', before: '', after: '' }] });
  await settle(0);
  assert.deepEqual(listed(), [2], 'chats missing from the list have no row');
  const line = messages.rows.get(2).children.at(-1);
  assert.equal(line.className, 'match-line');
  assert.deepEqual(line.children.map(n => n.textContent ?? n), ['the ', 'lifetime', ' of it']);
  input.keydown({ key: 'Enter', target: input, preventDefault() {} });
  messages.rows.get(2).click();
  assert.deepEqual(shown, [[2, match], [2, match]], 'open the chat at the message');
  type('secret'); await settle(260);
  answers[2].resolve({ matches: [{ session_id: 2, match: null, before: '', after: '' }] });
  await settle(0);
  assert.deepEqual(messages.rows.get(2).children.at(-1).children, ['In a hidden credential']);
  type('nothing'); await settle(260);
  answers[3].reject(new Error('offline')); await settle(0);
  assert.match(rows.children[0].textContent, /could not be searched/);
  type('');
  assert.equal(messages.rows.get(2).children.length, 3, 'clearing removes the lines');
}
