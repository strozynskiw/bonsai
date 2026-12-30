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
  getAttribute(name) { return this[name]; }
  querySelector() { return null; }
  setAttribute(name, value) { this[name] = value; }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  get selectedOptions() { return this.options.filter(node => node.value === this.value); }
  get options() { return this.children.flatMap(node => node.children.length ? node.children : [node]); }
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
globalThis.window = Object.assign(new EventTarget(), { matchMedia: () => phone });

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
  newAgent: () => {},
  rerender: () => view.render(sessions, [], now),
  open: id => opened.push(id),
  spawn: text => new Promise(resolve => { launches.push(text); finish = resolve; }),
});
view.setLimit(3);
view.setAutonomy({ levels: [{id:'ask'}] });

// History may only have older work. Keep its explanation and toggle in reach.
for (const [small, title, hint] of [[false, 'Done', 'Nothing finished today.'], [true, 'Recent', 'No recent agents.']]) {
  phone.matches = small;
  view.render(sessions.slice(1), [], now);
  const history = view.board.children.find(node => node['aria-label'] === title);
  assert.equal(history.children.find(node => node.className === 'meta column-empty').textContent, hint);
  assert.ok(history.children.includes(view.more));
  assert.equal(view.more['aria-expanded'], 'false');
}
phone.matches = false;
view.render(sessions, [], now);
const sections = () => view.board.children.map(node => node['aria-label']);
assert.deepEqual(sections(), ['Needs you', 'Done']);
assert.equal(view.current, 2);
view.cards[1].click();
assert.equal(view.current, 1);
// The activity preview is plain text. Preserve tool output and literal
// punctuation while removing inline code markers from the assistant's reply.
{
  const timer = globalThis.setTimeout;
  let load;
  view.hooks.tail = async () => ({ transcript: [
    { type: 'assistant_message', data: { text: 'Fixed `parse_amount` in `src/parser.py:3`' } },
    { type: 'assistant_message', data: { text: 'Still typing `next' } },
    { type: 'assistant_message', data: { text: 'Keep ``a`` and \\`literal`' } },
    { type: 'tool_activity', data: { name: 'bash', arguments: JSON.stringify({command: 'echo `date`'}), status: 'succeeded' } },
  ] });
  try {
    globalThis.setTimeout = cb => { load = cb; };
    view.render([{ ...sessions[0], updated_at_ms: now + 1 }, ...sessions.slice(1)], [], now);
    await load();
  } finally {
    globalThis.setTimeout = timer;
    delete view.hooks.tail;
  }
  const lines = view.log.children.slice(1).map(row => row.children[0].textContent);
  assert.deepEqual(lines, ['Fixed parse_amount in src/parser.py:3', 'Still typing `next', 'Keep ``a`` and \\`literal`', '$ echo `date`']);
}
assert.deepEqual([...view.tabs.values()].map(button => button.textContent), ['List', 'Board']);
assert.equal(view.timing['aria-pressed'], 'false');
view.timing.click();
assert.equal(view.timing['aria-pressed'], 'true');
assert.equal(view.tabs.get('desk')['aria-pressed'], 'true');
assert.equal(view.range.hidden, false);
assert.equal(view.current, 1);
view.tabs.get('board').click();
assert.deepEqual(sections(), ['Done']);
const heading = node => node.children.find(child => child.className === 'card-head')
  .children.find(child => child.className === 'card-title');
assert.equal(heading(view.cards[0]).title, sessions[0].title, 'Hovering a board card reveals the full chat name');
assert.ok(view.timing.hidden && view.range.hidden);
view.tabs.get('desk').click();
assert.equal(heading(view.info.children[0]).title, sessions[0].title, 'The detail heading exposes the full chat name');
assert.equal(view.range.hidden, false, 'returning to List keeps the timeline');
view.timing.click();
view.more.focus();
view.more.dispatchEvent(new Event('click'));
assert.equal(view.more['aria-expanded'], 'true');
assert.equal(document.activeElement, view.more);
view.more.dispatchEvent(new Event('click'));
assert.equal(view.more['aria-expanded'], 'false');
view.more.focus();
view.render(sessions.slice(0, 2), [], now);
assert.equal(document.activeElement, view.filter, 'disappearing history controls restore navigation focus');
view.render(sessions, [], now);

view.filter.typeValue('archive');
assert.deepEqual(sections(), ['Done']);
assert.match(view.capacityLine, /^1 of 3 agent slots/);
phone.matches = true;
view.render(sessions, [], now);
assert.deepEqual(sections(), ['Recent']);
view.filter.typeValue('missing');
assert.equal(view.board.children[0].role, 'status');
view.clear.dispatchEvent(new Event('click'));
assert.equal(document.activeElement, view.filter);
assert.deepEqual(sections(), ['Needs you','Recent']);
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
view.text.press('Enter', {shiftKey:true});
assert.deepEqual(launches, []);
view.text.press('Enter');
view.text.typeValue('next task');
view.text.press('Enter', { metaKey: true });
assert.deepEqual(launches, ['new task']);
finish(true);
await Promise.resolve();
assert.equal(view.text.value, 'next task');

view.text.press('Enter', { metaKey: true });
finish(true);
await Promise.resolve();
assert.deepEqual(launches, ['new task', 'next task']);
assert.equal(view.text.value, '');
assert.equal(view.start.disabled, true);


// No session exists yet. Keep the attachment local through failures and
// remove only the admitted image if a second draft is already in progress.
{
  const sent = [];
  const original = view.hooks.spawn;
  view.hooks.spawn = (...args) => new Promise(resolve => {
    sent.push(args.at(-1).map(image => image.name));
    finish = resolve;
  });
  const image = name => Object.assign(new Blob(['pixel'], {type:'image/png'}), {name});
  view.images.read = async () => 'AAAA';
  const adding = view.images.add(null, [image('one.png')]);
  assert.ok(view.start.disabled, 'wait for decoding');
  await adding;
  assert.equal(view.start.disabled, false, 'image-only first message');
  view.text.press('Enter');
  finish(false);
  await Promise.resolve();
  assert.equal(view.images.list(null).length, 1);
  view.text.press('Enter');
  await view.images.add(null, [image('two.png')]);
  finish(true);
  await Promise.resolve();
  assert.deepEqual(sent, [['one.png'], ['one.png']]);
  assert.deepEqual(view.images.list(null).map(image => image.name), ['two.png']);
  view.images.remove(null, view.images.list(null).map(image => image.key));
  view.hooks.spawn = original;
}

const models = {
  default: { provider_id: 'mock', model: 'default-model' },
  groups: [{ provider_id: 'mock', label: 'Mock', models: ['default-model', 'chosen-model'] }],
};
// The server supplies the exact catalog-or-provider decision. Missing
// capability data from older servers stays unknown, not text-only.
{
  view.images.read = async () => 'AAAA';
  await view.images.add(null, [Object.assign(new Blob(['pixel'], {type:'image/png'}), {name:'one.png'})]);
  const capabilities = {'default-model':{supports_images:false}, 'chosen-model':{supports_images:true}};
  const catalog = {...models, groups:[{...models.groups[0], capabilities}]};
  view.selection = null;
  view.setModels(catalog);
  assert.equal(view.start.disabled, true, 'the default text-only model cannot send images');
  view.selection = {provider_id:'mock',model:'chosen-model'};
  view.setModels(catalog);
  assert.equal(view.start.disabled, false);
  view.selection = {provider_id:'mock',model:'default-model'};
  view.setModels(catalog);
  assert.equal(view.start.disabled, true);
  assert.equal(view.images.list(null).length, 1, 'changing model keeps the draft');
  view.setModels(models);
  assert.equal(view.start.disabled, false, 'older servers remain authoritative');
  view.images.remove(null, view.images.list(null).map(image => image.key));
  view.selection = null;
}
view.setModels({groups: []});
view.text.typeValue('Waiting for setup');
assert.equal(view.model.textContent, 'Connect provider');
assert.equal(view.model.disabled, false);
assert.equal(view.start.disabled, true);
let setupRequests = 0;
view.model.addEventListener('click', () => setupRequests++);
view.text.press('Enter');
assert.equal(setupRequests, 1, 'Enter opens setup without submitting a draft');
view.setModels(models);
assert.equal(view.text.value, 'Waiting for setup');
assert.equal(view.start.disabled, false);
assert.equal(view.model.textContent, 'default-model');
view.selection = {provider_id:'mock', model:'chosen-model'};
view.setModels({ ...models, default: { provider_id: 'mock', model: 'new-default' } });
assert.equal(view.model.textContent, 'chosen-model');
view.text.typeValue('Check settings');
assert.equal(view.start.disabled, false);
view.setAutonomy({ levels: [] });
assert.equal(view.start.disabled, true);
view.setAutonomy({ levels: [{ id: 'ask' }] });
assert.equal(view.start.disabled, false);
view.setModels(null);
assert.equal(view.model.hidden, false);
assert.equal(view.start.disabled, true, 'An explicit choice cannot silently fall back to another model');
assert.match(view.model.textContent, /unavailable/);
view.setModels(models);
assert.equal(view.start.disabled, false);
view.selection = null;
view.setModels(null);
assert.equal(view.model.hidden, true);
view.filter.value = '';
phone.matches = false;
view.render([{ id: 8, updated_at_ms: now, completion_status: 'completed', worktree: { id: 'ready' } }], [], now);
assert.equal(view.board.children[0].className, 'column review-next', 'the lane must not inherit full-screen Review layout');
// The old saved scope and grouping survive a timing change and a reload.
{
  const prefs = new Map([['bonsai.mission', JSON.stringify({scope:'one',group:'project'})]]);
  globalThis.localStorage = {getItem: key => prefs.get(key), setItem: (key,value) => prefs.set(key,value)};
  try {
    const solo = new MissionView(new Element(), view.hooks);
    solo.render([sessions[0]], [], now);
    assert.ok(solo.board.hidden && !solo.info.hidden, 'one completed conversation needs no second copy');
    solo.step(1);
    assert.equal(document.activeElement, solo.cards[0], 'keyboard travel never opens a chat');
    solo.cards[0].click();
    assert.equal(opened.at(-1), 1);
    solo.timing.click();
    const restored = new MissionView(new Element(), view.hooks);
    restored.render([sessions[0]], [], now);
    assert.deepEqual(restored.choices.map(node => node.value), ['one','project']);
    assert.ok(!restored.board.hidden && !restored.range.hidden);
  } finally { delete globalThis.localStorage; }
}
// A model and autonomy picked for one draft survive a preference refresh.
// The next successful submission returns the form to the saved defaults.
view.setAutonomy({levels:[{id:'ask'}, {id:'balanced'}]});
const defaults = {mode:'code', isolation:'auto', goal:false, autonomy:'ask', model:models.default};
view.applyDefaults(defaults, models);
view.autonomy.value = 'balanced';
view.autonomy.dispatchEvent(new Event('change'));
view.selection = {provider_id:'mock', model:'chosen-model'};
view.edited.add('model');
view.applyDefaults(defaults, models);
assert.equal(view.autonomy.value, 'balanced');
assert.equal(view.model.textContent, 'chosen-model');
view.text.typeValue('One-off choices');
view.text.press('Enter');
finish(true);
await Promise.resolve();
assert.equal(view.autonomy.value, 'ask');
assert.equal(view.model.textContent, 'default-model');

// Menu values are DOM strings even for settings backed by booleans and
// numeric timeline ranges. Never select by the translated display name.
{
  const { selectField } = await import(`${dir}/dom.js`);
  const select = selectField([[false, 'Off'], [true, 'On', 'Until done'], [30, '30 min']], 'Duration', 'duration');
  assert.equal(select['aria-label'], 'Duration');
  assert.equal(select.className, 'duration');
  assert.deepEqual(select.children.map(option => [option.value, option.textContent]), [
    ['false', 'Off'], ['true', 'On'], ['30', '30 min'],
  ]);
  assert.equal(select.children[1].title, 'Until done');
  assert.deepEqual(selectField([]).children, []);
}

const controls = node => [node, ...node.children.flatMap(controls)];
const fields = controls(view.form);
for (const [label, selected, title] of [
  ['Where it runs', 'worktree', 'Use a separate Git worktree'],
  ['Agent', 'plan', 'Plan first in read-only mode'],
]) {
  const menu = fields.find(select => select['aria-label'] === label);
  const initial = menu.title;
  assert.ok(initial);
  menu.value = selected;
  menu.dispatchEvent(new Event('change'));
  assert.equal(menu.title, title);
  view.applyDefaults(defaults, models);
  assert.equal(menu.value, selected);
  assert.equal(menu.title, title);
  view.edited.clear();
  view.applyDefaults(defaults, models);
  assert.equal(menu.title, initial);
}

// Both polite progress and urgent errors must keep their role, class and
// literal text even when the message contains provider-supplied markup.
{
  const { liveRegion } = await import(`${dir}/dom.js`);
  for (const role of ['status', 'alert']) {
    const message = '<b>provider</b>';
    const node = liveRegion(role, 'span', 'meta', message);
    assert.equal(node.role, role);
    assert.equal(node.className, 'meta');
    assert.equal(node.textContent, message);
    assert.deepEqual(node.children, []);
    const empty = liveRegion(role, 'p', 'error');
    assert.equal(empty.role, role);
    assert.equal(empty.textContent, undefined);
  }
}

// The board has room for one preview of the task. A generated title
// ending in an ellipsis must not repeat the beginning of a long brief.
{
  const board = new MissionView(new Element(), view.hooks);
  board.mode = 'board';
  const prefix = 'Update ' + 'the project guide '.repeat(3);
  const brief = prefix + 'for new contributors';
  board.render([
    { id: 8, title: prefix + '…', goal_objective: brief, updated_at_ms: now },
    { id: 9, title: 'Run checks', goal_objective: 'Test the examples', updated_at_ms: now },
  ], [], now);
  const [same, different] = board.cards;
  const detail = node => node.children.find(n => n.className === 'card-brief');
  assert.equal(detail(same), undefined, 'do not repeat a shortened task title');
  assert.equal(same.children[0].children.find(n => n.className === 'card-title').textContent, brief);
  assert.equal(detail(different).textContent, 'Test the examples');
}

console.log('mission view checks passed');
