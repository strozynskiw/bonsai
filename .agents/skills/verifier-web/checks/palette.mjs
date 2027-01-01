import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { Palette, arrangeCommands, buildCommands, filterCommands, slashCommands, wireCompletions, mentionAt, fileToken, strayCommand } = await import(`${dir}/palette.js`);

const calls = [];
const act = new Proxy({}, { get: (_, name) => (...args) => calls.push([name, ...args]) });
const levels = ['ask', 'balanced', 'yolo'].map((id) => ({ id, label: id, summary: `${id} summary` }));

const ctx = (session, extra = {}) => ({
  session,
  sessions: [{ id: 1, title: 'fix auth', meta: '3m' }, { id: 2, title: 'Session 2', meta: '1h' }],
  autonomy: { level: 'balanced', levels },
  mac: true,
  ...extra,
});
const ids = (commands) => commands.map((c) => c.id);

// Layout is local, so a read-only chat can toggle it too. Phone and
// non-chat surfaces omit it instead of displaying an unavailable action.
for (const focused of [true, false]) {
  const options = { mac: focused, focused };
  const chat = buildCommands(ctx({ id: 2, readOnly: true }, options), act);
  const [toggle] = filterCommands(chat, 'focus mode');
  assert.equal(toggle.label, focused ? 'Exit focus mode' : 'Enter focus mode');
  assert.equal(toggle.detail, focused ? '⌘\\' : 'Ctrl+\\');
  toggle.run();
  assert.deepEqual(calls.pop(), ['toggleFocus']);
  assert.ok(!ids(buildCommands(ctx(null, options), act)).includes('focus-mode'));
}

// Idle session with an active goal and changes.
const idle = buildCommands(ctx({ id: 2, running: false, readOnly: false, stopping: false, goalState: 'active', hasChanges: true }), act);
assert.deepEqual(ids(idle), ['review', 'test', 'build', 'finish', 'focus', 'find-chat', 'context', 'compact', 'plan-open', 'mode-planning', 'goal-edit', 'goal-pause', 'goal-clear', 'rewind', 'fork', 'btw', 'rename', 'export-markdown', 'export-json', 'new', 'home', 'plans', 'settings', 'session-1', 'session-2', 'autonomy-ask', 'autonomy-balanced', 'autonomy-yolo', 'authorize']);
assert.equal(idle.find((c) => c.id === 'autonomy-balanced').detail, 'current');

// Running: stop is first; paused goal offers resume; no changes, no review.
const running = buildCommands(ctx({ id: 2, running: true, readOnly: false, stopping: false, goalState: 'paused', hasChanges: false }), act);
assert.deepEqual(ids(running).slice(0, 2), ['focus', 'stop'], 'the preselected row never stops the run');
assert.equal(running[1].detail, '⌘.');
assert.ok(ids(running).includes('goal-resume'));

// Stopping hides stop; read-only hides every session action; no goal → "Set a goal".
assert.ok(!ids(buildCommands(ctx({ id: 2, running: true, readOnly: false, stopping: true, goalState: null, hasChanges: false }), act)).includes('stop'));
const ro = buildCommands(ctx({ id: 2, running: true, readOnly: true, stopping: false, goalState: 'active', hasChanges: true }), act);
assert.deepEqual(ids(ro), ['find-chat', 'context', 'plan-open', 'rewind', 'export-markdown', 'export-json', 'new', 'home', 'plans', 'settings', 'session-1', 'session-2', 'autonomy-ask', 'autonomy-balanced', 'autonomy-yolo', 'authorize']);
const noGoal = buildCommands(ctx({ id: 2, running: false, readOnly: false, stopping: false, goalState: null, hasChanges: false }), act);
assert.equal(noGoal.find((c) => c.id === 'goal-edit').label, 'Set a goal');

// One allowed level → no autonomy rows; no session → new + all sessions.
const capped = buildCommands(ctx(null, { autonomy: { level: 'ask', levels: levels.slice(0, 1) }, mac: false }), act);
assert.deepEqual(ids(capped), ['new', 'plans', 'settings', 'session-1', 'session-2', 'authorize']);
assert.deepEqual(ids(filterCommands(capped, 'density')), ['settings']);
assert.ok(ids(buildCommands(ctx(null, { canGoHome: true }), act)).includes('home'));

// Runs call through.
idle.find((c) => c.id === 'goal-pause').run();
idle.find((c) => c.id === 'autonomy-yolo').run();
idle.find((c) => c.id === 'autonomy-balanced').run(); // current: no call
idle.find((c) => c.id === 'session-1').run();
assert.deepEqual(calls, [['goal', 'pause'], ['autonomy', 'yolo'], ['select', 1]]);
capped.find((c) => c.id === 'settings').run();
assert.deepEqual(calls.at(-1), ['settings']);

// Filtering: every word must match; label prefix first, then word starts.
assert.deepEqual(ids(filterCommands(idle, 'yolo')), ['autonomy-yolo']);
assert.deepEqual(ids(filterCommands(idle, 'goal')), ['goal-edit', 'goal-pause', 'goal-clear']);
assert.deepEqual(ids(filterCommands(idle, 'pa go')), ['goal-pause']);
assert.deepEqual(ids(filterCommands(idle, 'auth')), ['session-1', 'authorize']);
assert.deepEqual(ids(filterCommands(idle, '#1')), ['session-1']);
const history = [73, 7].map(id => ({id:'session-' + id, group:'Delete', label:'Same title', keywords:'mock'}));
assert.deepEqual(ids(filterCommands(history, '#7 mock')), ['session-7']);
assert.deepEqual(ids(filterCommands(history, '#7 missing')), []);
assert.deepEqual(ids(filterCommands(idle, 'diff')), ['review']);
assert.deepEqual(ids(filterCommands(idle, 'zzz')), []);
assert.equal(filterCommands(idle, '').length, idle.length);
assert.deepEqual(ids(filterCommands(running, 'st')).slice(0, 1), ['stop']);
// Preserve discovery order within each match class. The model picker
// keeps provider groups intact even when another match is more specific.
const labels = ['Retest', 'Run test', 'Test all', 'Test', 'Test one', 'Unit test', 'Latest'];
const catalog = labels.map((label, id) => ({ id: String(id), group: 'Check', label }));
assert.deepEqual(ids(filterCommands(catalog, 'test')), ['3', '2', '4', '1', '5', '0', '6']);
assert.deepEqual(ids(filterCommands(catalog, 'test', true)), ids(catalog));
// Regex metacharacters in the query are literal.
assert.deepEqual(ids(filterCommands(idle, '(')), []);
{
  const sessions = [70, 7].map(id => ({ id, title: 'Same title', meta: '1 question' }));
  const choices = Array.from({ length: 83 }, (_, n) => ({ model: 'choice-' + n, provider_id: 'p', label: 'Provider' }));
  const all = buildCommands(ctx({ id: 3 }, { pending: 2, sessions, models: { choices } }), act);
  assert.equal(filterCommands(all, '').length, all.length);
  assert.equal(filterCommands(all, 'provider').length, 84);
  assert.ok(ids(filterCommands(all, 'provider')).includes('authorize'));
  assert.ok(ids(all).indexOf('settings') < ids(all).indexOf('model-p-choice-0'));
  assert.equal(filterCommands(all, '#7')[0].detail, '#7 · 1 question');
  assert.deepEqual(ids(filterCommands(all, 'session #7')), ['session-7']);
  assert.deepEqual(ids(filterCommands(all, '#7')), ['session-7']);
  assert.deepEqual(filterCommands(all, '#3'), []);
  const here = filterCommands(idle, '#2')[0];
  assert.equal(here.detail, '#2 · current');
  here.run();
  assert.deepEqual(calls.pop(), ['currentSession']);
  assert.equal(ids(filterCommands(all, 'session question')).filter(id => id.startsWith('session-')).length, 2);
  assert.equal(filterCommands(all, 'needs you')[0].detail, '2 waiting');
  assert.equal(slashCommands('/inbox', buildCommands(ctx(null, { pending: 0 }), act))[0].id, 'inbox');
  slashCommands('/inbox', all)[0].run();
  assert.deepEqual(calls.pop(), ['inbox']);
}
// Waiting for the busy checkout: the move is offered, and only then.
const waiting = buildCommands(ctx({ id: 2, running: false, readOnly: true, stopping: false, goalState: null, hasChanges: false, canMoveToWorktree: true }), act);
assert.equal(ids(waiting)[0], 'worktree-continue');
waiting[0].run();
assert.deepEqual(calls.at(-1), ['continueInWorktree']);
assert.ok(!ids(ro).includes('worktree-continue'));
assert.ok(!ids(idle).includes('worktree-continue'));
console.log('palette checks passed');

// The full palette: recent commands, this chat, navigation, chats, settings.
{
  const saved = new Map();
  const storage = { getItem: key => saved.get(key) ?? null, setItem: (key, value) => saved.set(key, value) };
  const page = { id: 'settings-Agents', group: 'Settings', label: 'Agents', run() {} };
  const folder = { id: 'project-other', group: 'Project', label: 'other', run() {} };
  const open = () => arrangeCommands([page, folder, ...idle], storage);
  assert.deepEqual(ids(open()).slice(0, 4), ['review', 'test', 'build', 'finish']);
  const groups = open().map(c => c.group).filter((group, i, all) => all.lastIndexOf(group) === i);
  assert.deepEqual(groups.slice(-5), ['Go to', 'Project', 'Chat', 'Autonomy', 'Settings']);
  assert.equal(open().length, idle.length + 2);
  assert.equal(open().find(c => c.id === 'new').label, 'New chat');
  assert.equal(filterCommands(open(), 'new chat')[0].id, 'new');
  assert.equal(filterCommands(open(), 'new agent')[0].id, 'new', 'the old name still finds it');

  const run = id => open().find(c => c.id === id).run();
  for (const id of ['context', 'plan-open', 'home', 'new', 'home']) run(id);
  assert.deepEqual(ids(open()).slice(0, 4), ['home', 'new', 'plan-open', 'review'], 'newest first, once each, three at most');
  assert.equal(open()[0].group, 'Recent');
  assert.equal(open().length, idle.length + 2, 'a recent command is not listed twice');
  assert.deepEqual(ids(filterCommands(open(), 'go to mission')), ['home'], 'its own group still matches');

  // Repeating a search opens the same settings page as the first time.
  const general = { id: 'settings', group: 'Go to', label: 'Settings', keywords: 'agents', run() {} };
  const settings = () => filterCommands(arrangeCommands([general, page], storage), 'settings agents');
  for (let i = 0; i < 2; i++) {
    assert.equal(settings()[0].id, 'settings-Agents');
    settings()[0].run();
  }

  // One stray Enter must not stop, remove or approve anything.
  const before = saved.get('bonsai.recentCommands');
  for (const id of ['goal-clear', 'autonomy-yolo', 'session-1', 'project-other', 'compact', 'rewind']) run(id);
  assert.equal(saved.get('bonsai.recentCommands'), before);
  saved.set('bonsai.recentCommands', '["autonomy-yolo","goal-clear","gone","test"]');
  assert.deepEqual(ids(open()).slice(0, 2), ['test', 'review']);
  for (const broken of ['{', '7', 'null']) {
    saved.set('bonsai.recentCommands', broken);
    assert.equal(ids(open())[0], 'review');
  }
  const blocked = { getItem() { throw Error('blocked'); }, setItem() { throw Error('blocked'); } };
  arrangeCommands(idle, blocked).find(c => c.id === 'home').run();
  assert.deepEqual(calls.at(-1), ['home']);
  console.log('palette order and recent commands ok');
}

// Export (BACKLOG #11): a read, so offered read-only too, and never
// without an open session.
{
  const exported = (cmds) => ids(cmds).filter((id) => id.startsWith('export-'));
  assert.deepEqual(exported(idle), ['export-markdown', 'export-json']);
  assert.deepEqual(exported(ro), ['export-markdown', 'export-json']);
  assert.deepEqual(exported(buildCommands(ctx(null), act)), []);
  idle.find((c) => c.id === 'export-json').run();
  assert.deepEqual(calls.at(-1), ['exportSession', 'json']);
  assert.deepEqual(ids(filterCommands(idle, 'download md')), ['export-markdown']);
  const { downloadName, downloadText } = await import(`${dir}/api.js`);
  assert.equal(downloadName('attachment; filename="bonsai-session-7.md"', 'x.md'), 'bonsai-session-7.md');
  assert.equal(downloadName('attachment; filename="../etc/passwd"', 'x.md'), 'x.md');
  assert.equal(downloadName(null, 'x.json'), 'x.json');
  // The desktop app reports each download; WebKitGTK omits the path of a failed one.
  assert.equal(downloadText('/me/Downloads/a (1).md', true), 'Saved to /me/Downloads/a (1).md');
  assert.match(downloadText('/me/Downloads/a.md', false), /^Could not save \/me\/Downloads\/a\.md\. /);
  assert.match(downloadText(null, false), /^Could not save the file\. /);
  console.log('export ok');
}

// Plan canvas (BACKLOG #15): open it always; switch agents and start from
// the plan only while idle and writable.
{
  const base = { id: 2, running: false, readOnly: false, stopping: false, goalState: null, hasChanges: false };
  const planning = buildCommands(ctx({ ...base, mode: 'planning', hasPlan: true }), act);
  assert.deepEqual(ids(planning).filter((id) => /^(plan|mode)-/.test(id)), ['plan-open', 'mode-coding', 'plan-start']);
  planning.find((c) => c.id === 'plan-start').run();
  assert.deepEqual(calls.at(-1), ['startPlan', null]);
  planning.find((c) => c.id === 'mode-coding').run();
  assert.deepEqual(calls.at(-1), ['setMode', 'coding']);
  const busy = buildCommands(ctx({ ...base, running: true, mode: 'planning', hasPlan: true }), act);
  assert.deepEqual(ids(busy).filter((id) => /^(plan|mode)-/.test(id)), ['plan-open']);
  const empty = buildCommands(ctx({ ...base, mode: 'coding', hasPlan: false }), act);
  assert.deepEqual(ids(empty).filter((id) => /^(plan|mode)-/.test(id)), ['plan-open', 'mode-planning']);
  assert.equal(empty.find((c) => c.id === 'plan-open').detail, 'no plan yet');
  console.log('plan palette ok');
}

// The chat picker reuses the active session's actions. It must not turn a
// path, a pasted script, or an arbitrary model or session name into an action.
{
  const choices = [];
  const all = [...idle, { id: 'model-1', label: '/stop', run: assert.fail }];
  const slash = (value, commands = all) => slashCommands(value, commands, items => choices.push(ids(items)));
  for (const value of ['hello /plan', '/tmp/app', '//', ' /goal', '/goal\n', '/goal pause', '/stop', '/clear', '/yolo', 'foo', '']) {
    assert.deepEqual(slash(value), [], value);
  }
  assert.deepEqual(ids(slash('/MoDe')), ['mode', 'model']);
  assert.deepEqual(ids(slash('/plan')), ['plan', 'plans']);
  assert.deepEqual(ids(slash('/model', running)), []);
  assert.deepEqual(ids(slash('/mode', running)), []);
  assert.deepEqual(ids(slash('/review', running)), []);
  assert.deepEqual(ids(slash('/', [])), []);
  const checks = ['test', 'finish'].map(id => ({ id, label: id, run: () => calls.push([id]) }));
  slash('/test', checks)[0].run();
  assert.deepEqual(calls.at(-1), ['test']);
  slash('/commit', checks)[0].run();
  assert.deepEqual(calls.at(-1), ['finish'], 'the commit form, never a message to the model');
  slash('/mode')[0].run();
  slash('/model')[0].run();
  slash('/goal')[0].run();
  slash('/autonomy')[0].run();
  assert.deepEqual(choices, [['mode-planning'], ['model-1'], ['goal-edit', 'goal-pause', 'goal-clear'],
    ['autonomy-ask', 'autonomy-balanced', 'autonomy-yolo']]);
  slash('/goal', noGoal)[0].run();
  assert.deepEqual(calls.at(-1), ['editGoal']);
  slash('/plan')[0].run();
  assert.deepEqual(calls.at(-1), ['openPlan']);
  slash('/commands')[0].run();
  assert.deepEqual(choices.at(-1), ids(all));
  console.log('composer command filtering passed');
}

// Drive the real keyboard handlers. A changing session or disappearing
// command cannot consume a draft or trigger an action from an old list.
{
  class Element extends EventTarget {
    dataset = {};
    attrs = new Map();
    classList = { toggle() {} };
    hasAttribute(name) { return this.attrs.has(name); }
    setRangeText(value, start, end) {
      this.value = this.value.slice(0, start) + value + this.value.slice(end);
      this.selectionStart = this.selectionEnd = start + value.length;
    }
    children = [];
    setAttribute(name, value) { this.attrs.set(name, value); }
    getAttribute(name) { return name === 'data-index' ? this.dataset.index : this.attrs.get(name); }
    removeAttribute(name) { this.attrs.delete(name); }
    append(...children) { this.children.push(...children); }
    replaceChildren(...children) { this.children = children; }
    querySelectorAll() { return this.children; }
    querySelector() { return this.children[0]; }
    scrollIntoView() {}
    focus() { document.activeElement = this; }
  }
  let created = 0;
  globalThis.document = { createElement() { created++; return new Element(); } };
  const input = new Element();
  const popup = new Element();
  const list = new Element();
  list.id = 'slash-list';
  popup.append(list);
  let generation = 1;
  let actions = idle;
  const searches = [];
  wireCompletions(input, popup, {
    commands: () => actions, open: assert.fail, generation: () => generation,
    search: (query, signal) => new Promise(resolve => searches.push({ query, signal, resolve })),
  });
  function type(value, inputType = 'insertText', caret = value.length) {
    input.value = value;
    input.selectionStart = input.selectionEnd = caret;
    input.dispatchEvent(Object.assign(new Event('input'), { inputType }));
  }
  function press(key, flags = {}) {
    const event = Object.assign(new Event('keydown', { cancelable: true }), { key, ...flags });
    input.dispatchEvent(event);
    return event.defaultPrevented;
  }
  const active = () => input.getAttribute('aria-activedescendant');
  {
    const dialog = new Element();
    const controls = { '.previous': new Element(), '.next': new Element(), output: new Element(), '.palette-keys': new Element() };
    dialog.querySelector = name => controls[name];
    dialog.showModal = () => { dialog.open = true; };
    dialog.close = () => { dialog.open = false; };
    const search = new Element();
    const results = new Element();
    results.id = 'results';
    const palette = new Palette(dialog, search, results);
    const chosen = [];
    const many = Array.from({ length: 73 }, (_, i) =>
      ({ id: 'm' + i, label: 'item ' + i, group: 'Model', run: () => chosen.push(i) }));
    const key = (key, flags = {}) => search.dispatchEvent(Object.assign(new Event('keydown', { cancelable: true }), { key, ...flags }));
    const selected = () => search.getAttribute('aria-activedescendant');
    created = 0;
    palette.open(many);
    const mounted = () => results.children.reduce((sum, row) => sum + 1 + row.children.length, 0);
    assert.equal(created, mounted(), 'ordinary commands should not allocate unused model cells');
    assert.deepEqual(results.children[0].children.map(c => c.className), ['marker', 'group', 'label', 'detail']);
    assert.equal(results.children.length, 12);
    assert.equal(controls.output.textContent, '1–12 of 73');
    assert.equal(controls['.previous'].disabled, true);
    key('ArrowUp');
    assert.equal(selected(), 'results-72');
    assert.equal(controls['.next'].disabled, true);
    assert.equal(results.children[0].getAttribute('aria-posinset'), '73');
    assert.equal(results.children[0].getAttribute('aria-setsize'), '73');
    key('ArrowDown');
    assert.equal(selected(), 'results-0');
    key('PageDown', { isComposing: true });
    assert.equal(selected(), 'results-0');
    key('PageDown');
    key('ArrowUp');
    assert.equal(selected(), 'results-11');
    key('ArrowDown');
    assert.equal(selected(), 'results-12');
    key('PageUp');
    for (let n = 0; n < 6; n++) controls['.next'].dispatchEvent(new Event('click'));
    assert.equal(controls.output.textContent, '73–73 of 73');
    assert.equal(document.activeElement, search);
    key('Enter');
    assert.deepEqual(chosen, [72]);
    assert.equal(palette.isOpen, false);
    palette.open(many, 'Switch model');
    assert.equal(search.placeholder, 'Switch model');
    key('PageDown');
    search.value = 'item 68';
    search.dispatchEvent(new Event('input'));
    assert.equal(controls['.next'].hidden, true);
    assert.equal(controls.output.textContent, '1 result');
    assert.equal(selected(), 'results-0');
    assert.equal(results.children[0].children[2].textContent, 'item 68');
    search.value = 'missing';
    search.dispatchEvent(new Event('input'));
    assert.equal(selected(), undefined);
    assert.equal(controls.output.textContent, '0 results');
    key('Enter');
    assert.deepEqual(chosen, [72]);
    palette.close();
    created = 0;
    palette.open([{ ...many[0], size: '32k' }, many[1]], 'Switch model', true);
    assert.equal(created, mounted());
    const [first, next] = results.children;
    assert.deepEqual(first.children.map(c => c.className), ['group', 'marker', 'label', 'size', 'detail']);
    assert.equal(first.children[3].textContent, '32k');
    assert.equal(next.children[0].className, 'visually-hidden');
    assert.equal(next.children[3].textContent, '');
    palette.close();
  }
  type('/p');
  assert.equal(active(), 'slash-list-0');
  assert.equal(press('ArrowUp'), true);
  assert.equal(active(), 'slash-list-1');
  assert.equal(press('ArrowDown'), true);
  assert.equal(active(), 'slash-list-0');
  assert.equal(press('Escape'), true);
  assert.ok(popup.hidden);
  assert.equal(active(), undefined);
  assert.equal(input.value, '/p');
  assert.equal(press('Escape'), false, 'a second Escape reaches the composer');
  const before = calls.length;
  type('/plan', 'insertFromPaste');
  assert.ok(popup.hidden);
  for (const flags of [{ isComposing: true }, { metaKey: true }, { ctrlKey: true }, { shiftKey: true }]) {
    type('/plan');
    assert.equal(press('Enter', flags), false);
    assert.equal(input.value, '/plan');
  }
  type('/plan');
  generation++;
  press('Enter');
  assert.ok(popup.hidden);
  assert.equal(input.value, '/plan');
  type('/review');
  actions = running;
  press('Enter');
  assert.equal(input.value, '/review');
  assert.equal(calls.length, before);
  type('/plan');
  assert.equal(press('Enter'), true);
  assert.equal(input.value, '');
  assert.ok(popup.hidden);
  assert.deepEqual(calls.slice(before), [['openPlan']]);
  console.log('composer command keyboard handling passed');

  for (const text of ['user@mail', 'mail@', '@../file', '@/tmp', '@~', '@server:uri', '@x ', '@{a}', '@' + 'x'.repeat(257)]) {
    assert.equal(mentionAt(text, text.length), null, text);
  }
  assert.equal(mentionAt('read @main', 7), null);
  assert.deepEqual(mentionAt('read (@main)', 11), { start: 6, query: 'main' });
  assert.equal(fileToken('src/main.rs'), '@src/main.rs');
  assert.equal(fileToken('src/文档.md'), '@src/文档.md');
  assert.equal(fileToken('a}b\\c'), '@{a\\}b\\\\c}');
  assert.equal(fileToken('a,b'), '@{a,b}');

  // Run the delayed callbacks explicitly so there is no timing dependency.
  const realTimer = globalThis.setTimeout;
  const realClear = globalThis.clearTimeout;
  let next;
  globalThis.setTimeout = cb => (next = cb);
  globalThis.clearTimeout = () => { next = null; };
  try {
    type('read @');
    type('read @foo');
    next();
    const [first] = searches;
    assert.equal(first.query, 'foo');
    type('read @file please', 'insertText', 10);
    assert.ok(first.signal.aborted);
    const pending = next();
    const last = searches.at(-1);
    last.resolve({ files: ['src/Main file.rs', 'src/util.rs'] });
    await pending;
    assert.equal(active(), 'slash-list-0');
    first.resolve({ files: ['stale.txt'] });
    await Promise.resolve();
    assert.equal(press('Enter'), true);
    assert.equal(input.value, 'read @{src/Main file.rs} please');
    assert.equal(input.selectionEnd, 'read @{src/Main file.rs}'.length);
    assert.equal(next, null);
    type('see (@src)', 'insertText', 9);
    const inline = next();
    searches.at(-1).resolve({ files: ['src/main.rs'] });
    await inline;
    press('Enter');
    assert.equal(input.value, 'see (@src/main.rs)');
    assert.equal(next, null, 'selection before punctuation must not reopen the menu');
    type('inspect @{a b}', 'insertText', 13);
    const complete = next();
    searches.at(-1).resolve({ files: ['a b.txt'] });
    await complete;
    press('Enter');
    assert.equal(input.value, 'inspect @{a b.txt} ');
    type('inspect @src');
    const changed = next();
    generation++;
    searches.at(-1).resolve({ files: ['src/main.rs'] });
    await changed;
    assert.ok(popup.hidden);
    type('read @');
    const cancelled = next();
    press('Escape');
    searches.at(-1).resolve({ files: ['other.txt'] });
    await cancelled;
    assert.ok(popup.hidden);
    assert.equal(input.value, 'read @');
    type('read @missing');
    const empty = next();
    searches.at(-1).resolve({ files: [] });
    await empty;
    assert.equal(active(), undefined);
    assert.equal(press('Enter'), false);
  } finally {
    globalThis.setTimeout = realTimer;
    globalThis.clearTimeout = realClear;
  }
  console.log('file mention selection and cancellation passed');
}

// Provider setup remains available without a session and during a run.
for (const session of [null, { id: 2, running: true, readOnly: true }]) {
  const commands = buildCommands(ctx(session), act);
  slashCommands('/authorize', commands)[0].run();
  assert.deepEqual(calls.at(-1), ['authorize']);
}
{
  const available = [{ id: 'compact', label: 'Compact', run() {} }, { id: 'model-a', label: 'A', run() {} }, { id: 'mode-planning', label: 'Plan', run() {} }];
  assert.match(strayCommand('/modle', available), /No \/modle command here\. Did you mean \/model\?/);
  assert.match(strayCommand('/compact', available), /Choose \/compact from the list/);
  assert.doesNotMatch(strayCommand('/doctor', available), /Did you mean/);
  assert.match(strayCommand('/model', null), /once a chat is open/);
  for (const text of ['/etc/hosts', '/modle please', 'model', '/']) assert.equal(strayCommand(text, available), null, text);
}

// Both agent switches remain in the palette, with the same run guard as before.
{
  const { readFileSync } = await import('node:fs');
  const html = readFileSync(dir + '/index.html', 'utf8');
  const composer = html.match(/<form\b[^>]*\bid=["']?composer\b[\s\S]+?<\/form>/)?.[0];
  assert.ok(composer, 'the normal composer is present');
  assert.match(composer, /\bid=["']?model\b/);
  assert.match(composer, /\bid=["']?mode\b/);
  assert.doesNotMatch(composer, /\bid=["']?chat-mode\b/, 'agent mode uses the command palette');

  const base = { id: 2, running: false, readOnly: false, stopping: false };
  for (const [from, to] of [['coding', 'planning'], ['planning', 'coding']]) {
    const commands = (state) => buildCommands(ctx({ ...base, mode: from, ...state }), act);
    commands({}).find((c) => c.id === 'mode-' + to).run();
    assert.deepEqual(calls.at(-1), ['setMode', to]);
    for (const blocked of [{ running: true }, { readOnly: true }, { stopping: true }]) {
      assert.ok(!commands(blocked).some((c) => c.id.startsWith('mode-')));
    }
  }
}
