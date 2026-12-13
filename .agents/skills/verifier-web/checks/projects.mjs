// Exercise the origin-bound desktop navigation hook with two unrelated #7s.
import assert from 'node:assert/strict';

class Element extends EventTarget {
  value = '';
  dataset = {};
  style = {};
  children = [];
  classList = { add() {}, contains: name => name === 'home' && home };
  setAttribute(name, value) { this[name] = value; }
  append(...nodes) { this.children.push(...nodes); }
  after(...nodes) { this.following = nodes; }
  replaceChildren(...nodes) { this.children = nodes; }
  querySelector(name) { return document.querySelector(name); }
  add(option) { this.append(option); }
  click() { this.dispatchEvent(new Event('click')); }
  change(value) { this.value = value; this.dispatchEvent(new Event('change')); }
}

const nodes = new Map();
const get = key => {
  if (!nodes.has(key)) nodes.set(key, new Element());
  return nodes.get(key);
};
globalThis.requestAnimationFrame = fn => fn();
globalThis.document = { hasFocus: () => true, querySelector: get, createElement: () => new Element() };
globalThis.Option = class {
  constructor(name, value) { Object.assign(this, {name, value}); }
};
globalThis.location = {pathname: '/'};
globalThis.history = {replaceState: (_, __, path) => { location.pathname = path; }};
const events = [];
let home = false, refresh;
const peers = [
  {label: 'a', current: true, name: 'Apple'},
  {label: 'b', name: 'Pear', agents: [{id: 7, title: 'Peer', pending_interactions: 1}]},
  {label: 'saved-3', name: 'Grape', saved: true, agents: [{id: 2, title: 'Earlier'}]},
];
globalThis.window = {
  addEventListener() {},
  __BONSAI_DESKTOP__: {resume: 7},
  __TAURI_INTERNALS__: { async invoke(name, {event}) {
    assert.equal(name, 'projects');
    if (event.type === 'list') return [1, peers];
    events.push(event);
  } },
};
globalThis.setInterval = fn => { refresh = fn; };
await import('../../../../desktop/src/projects.js');
const bridge = window.__BONSAI_DESKTOP__.projects(() => {});
await refresh();
const picker = get('.brand').following[0].children[0];
assert.equal(picker.value, 'a');
const tree = get('#session-panel').children.at(-1);
assert.equal(tree.children.length, 2);
const [header, list] = tree.children[0].children;
assert.equal(header.title, 'Pear');
header.click();
assert.equal(list.hidden, true);
header.click();
const peer = list.children[0].children[0];
assert.equal(peer['aria-label'], 'Peer · Needs you');
peer.click();
assert.deepEqual(events.at(-1), {type: 'switch', label: 'b', destination:{chat:7}});
const filter = get('#filter');
filter.value = 'earlier';
filter.dispatchEvent(new Event('input'));
assert.equal(tree.children.length, 1);
tree.children[0].children[1].children[0].children[0].click();
assert.deepEqual(events.at(-1), {type:'switch', label:'saved-3', destination:{chat:2}});
get('.sidebar-head').following[0].click();
assert.equal(events.at(-1).type, 'pick');
const local = [{id: 7, title: 'Local', updated_at_ms: 10, goal_objective: 'private'}, {id: 9, updated_at_ms: 20}];
bridge.publish(local, [{id: 7, text: 'private'}]);
assert.equal(location.pathname, '/s/7', 'restore last selected chat even when another was updated later');
assert.equal(JSON.stringify(events).includes('private'), false);
assert.equal(events.at(-1).agents[1].queued, true);
bridge.selected(9);
assert.deepEqual(events.at(-1), {type: 'selected', id: 9});
location.pathname = '/';
bridge.publish(local);
assert.equal(location.pathname, '/', 'polling cannot reopen a chat');
home = true;
picker.change('b');
assert.deepEqual(events.at(-1), {type:'switch', label:'b', destination:'board'});
assert.equal(picker.value, 'a');
