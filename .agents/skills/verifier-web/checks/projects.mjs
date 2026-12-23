import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { matchesSessionScope } = await import(`${dir}/sidebar.js`);
let home = false, refresh;
class Element extends EventTarget {
  constructor(tag = 'div', className = '') { super(); Object.assign(this, { tag, className }); }
  value = ''; dataset = {}; style = {}; children = []; textContent = '';
  get classList() { return { add: name => { this.className += ' '+name; }, contains: name => name === 'home' ? home : this.className.split(' ').includes(name) }; }
  get options() { return this.children.flatMap(n => n.tag === 'optgroup' ? n.children : n); }
  setAttribute(name, value) { this[name] = value; }
  append(...nodes) { for (const n of nodes) { n.parentElement = this; this.children.push(n); } }
  contains(node) { return this === node || this.children.some(n => n.contains(node)); }
  after(...nodes) { this.following = nodes; this.insertSiblings(nodes, 1); }
  before(...nodes) { this.insertSiblings(nodes, 0); }
  insertSiblings(nodes, offset) { if (this.parentElement) { const p=this.parentElement; nodes.forEach(n => n.parentElement=p); p.children.splice(p.children.indexOf(this)+offset,0,...nodes); } }
  replaceChildren(...nodes) { if (this.contains(document.activeElement)) document.activeElement=document.body; this.children=[]; this.append(...nodes); }
  matches(selector) { return selector.startsWith('.') ? this.className.split(' ').includes(selector.slice(1)) : this.tag === selector; }
  querySelectorAll(selector) { return this.children.flatMap(n => [...(n.matches(selector) ? [n] : []),...n.querySelectorAll(selector)]); }
  querySelector(selector) { return this.querySelectorAll(selector)[0] ?? null; }
  closest(selector) { if (selector === '[hidden]' && this.hidden) return this; return this.parentElement?.closest(selector) ?? null; }
  add(option) { this.append(option); }
  focus() { document.activeElement = this; }
  click() { this.dispatchEvent(new Event('click')); }
  change(value) { this.value = value; this.dispatchEvent(new Event('change')); }
  key(key, flags={}) { this.dispatchEvent(Object.assign(new Event('keydown',{cancelable:true}),{key,...flags})); }
}
const nodes = new Map(), get = key => nodes.get(key);
for (const [key,tag,cls] of [['.shell','div','shell'],['#session-panel','nav','sidebar'],['#filter','input',''],['.project','div','project'],['.project-heading','div','project-heading'],['.sidebar-head','div','sidebar-head'],['.brand','a','brand'],['.all-sessions','a','all-sessions']]) nodes.set(key,new Element(tag,cls));
get('.sidebar-head').append(get('#filter'));
get('#session-panel').append(get('.all-sessions'),get('.sidebar-head'),get('.project-heading'),get('.project'));
const localEmpty = new Element('li','empty-list'); get('.project').append(localEmpty);
get('.shell').append(get('.brand'),get('#session-panel'));
globalThis.requestAnimationFrame = fn => fn();
globalThis.document = { body:new Element('body'), activeElement:null, hasFocus:()=>true, querySelector:get, createElement:tag=>new Element(tag) };
globalThis.Option = class extends Element { constructor(name,value) { super('option'); Object.assign(this,{textContent:name,value}); } };
globalThis.location = {pathname:'/'};
globalThis.history = {replaceState:(_,__,value)=>{location.pathname=value;}};
const events = [], peers = [
  {label:'a',current:true,name:'Apple'},
  {label:'b',name:'Pear',agents:[{id:7,title:'Peer',working:true,pending_interactions:1},{id:8,title:'Active peer',working:true},{id:9,title:'Queued peer',queued:true},{id:10,title:'Idle peer'}]},
  {label:'saved-3',name:'Grape',saved:true,agents:[{id:2,title:'Earlier'},{id:8,title:'Old active snapshot',working:true}]},
];
globalThis.window = Object.assign(new EventTarget(),{__BONSAI_DESKTOP__:{resume:7},__TAURI_INTERNALS__:{async invoke(name,{event}) {
  assert.equal(name,'projects'); if(event.type==='list')return[1,structuredClone(peers)]; events.push(event);
}}});globalThis.setInterval = fn => { refresh=fn; };
await import('../../../../desktop/src/projects.js');
const bridge=window.__BONSAI_DESKTOP__.projects(()=>{},matchesSessionScope);
await refresh();
const picker=get('.brand').following[0].children[0], tree=get('#session-panel').children.at(-1);
assert.equal(picker.value,'a');
assert.equal(picker.children[0].label,'Open projects');
assert.equal(picker.children[1].label,'Saved projects');
assert.equal(tree.children.length,2);
const [actions,list]=tree.children[0].children;
const [header,manage,add]=actions.children;
assert.match(add['aria-label'], /Pear/);
manage.click();assert.deepEqual(events.at(-1),{type:'switch',label:'b',destination:'history'});
tree.children[1].querySelectorAll('.icon-button')[1].click();
assert.deepEqual(events.at(-1),{type:'switch',label:'saved-3',destination:'new'});
assert.equal(header.title,'Pear · Open · 4');
assert.equal(header.children[1].hidden,true,'expanded projects show requests on their chats');
assert.match(tree.children[1].querySelector('.project-name').title,/Saved/);
header.click();assert.equal(list.hidden,true);
add.click();
assert.deepEqual(events.at(-1),{type:'switch',label:'b',destination:'new'});
assert.equal(list.hidden,true,'creating a chat leaves the project collapsed');
assert.equal(header.children[1].hidden,false);
assert.equal(header.children[1].textContent,'1 waiting');
header.click();
const peer=list.children[0].children[0];
assert.deepEqual(peer.children.slice(-2).map(n => n.textContent), ['Peer', 'Needs you']);
assert.equal(peer.children.at(-1).textContent,'Needs you');
assert.equal(list.children[1].children[0].children.at(-1).textContent,'Running');
assert.equal(list.children[2].children[0].children.at(-1).textContent,'Queued');
assert.equal(tree.children[1].children[1].children[1].children[0].children.length,1,'saved snapshots do not claim live status');
peer.click();assert.deepEqual(events.at(-1),{type:'switch',label:'b',destination:{chat:7}});
const filter=get('#filter'), eventCount=events.length;
header.click();assert.equal(list.hidden,true);
bridge.scope('needs');assert.equal(events.length,eventCount,'filtering is local and never opens a project');
assert.equal(tree.children.length,1);assert.equal(tree.children[0].children[1].children.length,1);
assert.equal(tree.children[0].children[1].hidden,false,'a work scope reveals matches in folded projects');
assert.equal(tree.children[0].querySelector('.project-name').children[1].textContent,'1');
filter.key('ArrowDown');assert.equal(document.activeElement.dataset.key,'b:7');
filter.key('Enter',{repeat:true});assert.equal(events.length,eventCount);
filter.key('Enter');assert.deepEqual(events.at(-1),{type:'switch',label:'b',destination:{chat:7}});
bridge.scope('running');assert.equal(tree.children.length,1);
const active=tree.children[0].children[1].children[0].children[0];
assert.equal(active.dataset.key,'b:8');active.focus();
peers[1].agents[1].working=false;await refresh();
assert.equal(tree.children.length,0);assert.equal(document.activeElement,filter,'a disappearing filtered row restores navigation focus');
bridge.scope('all');assert.equal(tree.children[0].children[1].hidden,true,'All restores the original fold state');
filter.value='earlier';filter.dispatchEvent(new Event('input'));
assert.equal(tree.children.length,1);tree.children[0].children[1].children[0].children[0].click();
assert.deepEqual(events.at(-1),{type:'switch',label:'saved-3',destination:{chat:2}});
// Reclassification updates both group text and picker even when names stay fixed.
peers[2].saved=false;await refresh();
assert.match(tree.children[0].querySelector('.project-name').title,/Open/);
assert.ok(picker.children[0].children.some(n=>n.value==='saved-3'));
filter.value='';filter.dispatchEvent(new Event('input'));
peers[1].loading=true;await refresh();
assert.equal(tree.children[0].querySelector('.project-name').children.at(-1).textContent,'Opening…');
const openingActions=tree.children[0].querySelectorAll('button');
assert.equal(openingActions.find(button=>button.dataset.key==='b:new').disabled,true);
assert.equal(picker.options.find(n=>n.value==='b').disabled,true);
bridge.scope('needs');assert.equal(tree.children.length,0,'opening projects do not establish live status');
peers[1].loading=false;bridge.scope('all');await refresh();
get('.project-heading').children[0].click();assert.equal(events.at(-1).type,'pick');
bridge.openInbox(peers[1],7);
assert.deepEqual(events.at(-1),{type:'switch',label:'b',destination:{inbox:7}});
bridge.commands(true).find(item => item.label === 'Earlier').run();
assert.deepEqual(events.at(-1),{type:'switch',label:'saved-3',destination:{chat:2}});
const local=[{id:7,title:'Local',updated_at_ms:10,goal_objective:'private',pending_requests:[{body:'private'}],todos:{completed:2,total:3,text:'private'},activity:'private'},{id:9,updated_at_ms:20}];
bridge.publish(local,[{id:7,text:'private'}]);
assert.equal(location.pathname,'/s/7');assert.equal(JSON.stringify(events).includes('private'),false);
assert.equal(events.at(-1).agents[1].queued,true);
assert.equal(events.at(-1).agents[1].progress_done,2);
bridge.selected(9);assert.deepEqual(events.at(-1),{type:'selected',id:9});
location.pathname='/';bridge.publish(local);assert.equal(location.pathname,'/','polling cannot reopen a chat');
home=true;picker.change('b');assert.deepEqual(events.at(-1),{type:'switch',label:'b',destination:'board'});assert.equal(picker.value,'a');

// The project switcher opens the current composer locally and routes peers
// through the desktop shell, including folders without a running server.
for (const id of ['#project-switch', '#sidebar-back', '#sidebar-options']) nodes.set(id, new Element('button'));
get('#session-panel').append(new Element('div', 'side-head'));
peers[2].saved = true;
let starts = 0;
const switcher = window.__BONSAI_DESKTOP__.projects(() => {}, matchesSessionScope, () => starts++);
await refresh();
switcher.mode('projects');
const choices = get('#session-panel').children.at(-1);
for (const project of peers) {
  const create = choices.querySelectorAll('button').find(b => b.dataset.key === project.label + ':new');
  assert.ok(create['aria-label'].includes(project.name));
  const before = events.length;
  create.click();
  assert.deepEqual(events.slice(before), project.current ? [] : [
    {type:'switch', label:project.label, destination:'new'},
  ]);
}
assert.equal(starts, 1);

// Each project says where it is and what it is doing; pinned ones keep the
// order the user gave them.
Object.assign(peers[0], {pinned:true, path:'~/code/apple'});
Object.assign(peers[1], {pinned:true, path:'~/work/pear', loading:false, agents:[{id:7,title:'Peer',working:true,pending_interactions:1},{id:8,title:'Busy',working:true}]});
peers[2].path = '~/code/grape';
await refresh();
const choice = label => choices.querySelectorAll('.choice').find(row => row.children[0].dataset.key === label);
const text = node => [node.textContent, ...node.children.map(text)].join('');
assert.deepEqual(choices.querySelectorAll('.side-label').map(n => n.textContent), ['Pinned', 'Recent']);
assert.equal(choice('b').querySelector('.where').textContent, '~/work/pear');
assert.equal(choice('b').querySelector('.stat').textContent, '1 waiting');
assert.equal(choice('saved-3').querySelector('.stat'), null, 'a saved project claims no live status');
filter.value = 'work/pear'; filter.dispatchEvent(new Event('input'));
assert.deepEqual(choices.querySelectorAll('.choice').map(row => row.children[0].dataset.key), ['b'], 'folders are searchable');
filter.value = ''; filter.dispatchEvent(new Event('input'));
choice('b').children[0].key('ArrowUp', {altKey:true});
assert.deepEqual(events.at(-1), {type:'order', label:'b', before:'a'});
choice('a').children[0].key('ArrowDown', {altKey:true});
assert.deepEqual(events.at(-1), {type:'order', label:'a', before:null});
const orders = events.length;
choice('a').children[0].key('ArrowUp', {altKey:true});
choice('saved-3').children[0].key('ArrowUp', {altKey:true});
assert.equal(events.length, orders, 'the first pin and unpinned projects stay where they are');

// Pins also follow the pointer, without the native drags the window keeps.
const pointer = (target, type, clientY, extra = {}) => target.dispatchEvent(Object.assign(new Event(type, {cancelable:true}), {button:0, clientY, ...extra}));
const lay = () => choices.querySelectorAll('.choice').forEach((row, i) => { row.getBoundingClientRect = () => ({top:i*50, bottom:i*50+50}); });
const pinned = () => choices.querySelectorAll('.choice').filter(row => row.dataset.sortable).map(row => row.dataset.sortable);
lay();
assert.deepEqual(pinned(), ['a', 'b'], 'only pins can be dragged');
pointer(choice('b').children[0], 'pointerdown', 75);
pointer(window, 'pointermove', 73);
assert.equal(choice('b').dataset.dragging, undefined, 'a click may shake a little');
pointer(window, 'pointermove', 10);
assert.equal(choice('a').dataset.drop, 'before');
pointer(window, 'pointerup', 10);
assert.deepEqual(events.at(-1), {type:'order', label:'b', before:'a'});
await new Promise(done => setTimeout(done));
lay();
const dropped = events.length;
pointer(choice('a').children[0], 'pointerdown', 25);
pointer(window, 'pointermove', 90);
assert.equal(choice('b').dataset.drop, 'after');
pointer(window, 'keydown', 0, {key:'Escape'});
pointer(window, 'pointerup', 90);
assert.equal(choice('b').dataset.drop, undefined);
assert.equal(events.length, dropped, 'Escape keeps the order');
pointer(choice('a').children[0], 'pointerdown', 25);
pointer(window, 'pointerup', 25);
assert.equal(events.length, dropped, 'a plain click does not reorder');
await new Promise(done => setTimeout(done));

// An explicit /new route takes precedence even with a remembered chat.
for (const [sessions, resume] of [[[], 0], [local, 0], [local, 7]]) {
  location.pathname = '/new';
  window.__BONSAI_DESKTOP__.resume = resume;
  const cold = window.__BONSAI_DESKTOP__.projects(() => {}, matchesSessionScope);
  cold.publish(null);
  cold.publish(sessions);
  assert.equal(location.pathname, '/new');
  location.pathname = '/';
  cold.publish(sessions);
  assert.equal(location.pathname, '/', 'polling respects navigation away from the composer');
}
console.log('project navigation checks passed');
