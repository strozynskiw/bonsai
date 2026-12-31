import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { parseRoute, routePath } = await import(`${dir}/route.js`);
const { normalizeDensity, loadDensity, saveDensity, loadTextSize, saveTextSize, trustLabel, settingsError } = await import(`${dir}/settings.js`);
const route = { session: null, review: false, plan: false, settings: true };
assert.deepEqual(parseRoute('/settings'), route);
assert.equal(routePath(route), '/settings');
assert.deepEqual(parseRoute('/settings/providers'), { session: null, review: false, plan: false });
// Preserve all three existing storage keys and reject values for other controls.
const { loadTheme, saveTheme } = await import(`${dir}/theme.js`);
{
  const prefs = new Map([['bonsai.theme', 'dark'], ['bonsai.textSize', 'larger'], ['bonsai.density', 'compact']]);
  const storage = { getItem: key => prefs.get(key), setItem: (key, value) => prefs.set(key, value) };
  assert.deepEqual([loadTheme(storage), loadTextSize(storage), loadDensity(storage)], ['dark','larger','compact']);
  saveTheme('large', storage);
  saveTextSize('compact', storage);
  saveDensity('light', storage);
  assert.deepEqual([...prefs], [['bonsai.theme', 'system'], ['bonsai.textSize', 'standard'], ['bonsai.density', 'comfortable']]);
}
const values = new Map();
const storage = { getItem: (key) => values.get(key) ?? null, setItem: (key, value) => values.set(key, value) };
assert.equal(loadTextSize(storage), 'standard');
for (const value of ['large', 'larger', 'standard']) {
  assert.equal(saveTextSize(value, storage), value);
  assert.equal(loadTextSize(storage), value);
}
assert.equal(saveTextSize('unknown', storage), 'standard');
assert.equal(loadTextSize({ getItem() { throw new Error('blocked'); } }), 'standard');
assert.throws(() => saveTextSize('large', { setItem() { throw new Error('blocked'); } }));
assert.equal(loadDensity(storage), 'comfortable');
assert.equal(saveDensity('compact', storage), 'compact');
assert.equal(loadDensity(storage), 'compact');
assert.equal(saveDensity('spacious', storage), 'comfortable');
assert.equal(normalizeDensity(null), 'comfortable');
assert.equal(loadDensity({ getItem() { throw new Error('blocked'); } }), 'comfortable');
assert.throws(() => saveDensity('compact', { setItem() { throw new Error('blocked'); } }));
assert.equal(trustLabel('trusted'), 'Trusted');
assert.equal(trustLabel('restricted'), 'Restricted');
assert.equal(trustLabel(null), 'Unknown');
assert.equal(trustLabel('allow'), 'Unknown');
assert.match(settingsError('scope_denied'), /workspace-wide read token/);
assert.match(settingsError('unauthorized'), /Reload/);
assert.match(settingsError('network'), /Refresh/);
console.log('settings checks passed');

// The master opt-in, OS permission and event filters are separate states.
const { SettingsView } = await import(`${dir}/settings.js`);
class Element extends EventTarget {
  children = [];
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  setAttribute(name, value) { this[name] = value; }
}
globalThis.document = { body: new Element(), createElement: () => new Element(), createElementNS: () => new Element() };
const notifications = { supported: true, enabled: false, kinds: { done: false } };
let attempts = 0, accept, fail;
const update = () => settings.render({ notifications });
const root = new Element();
const settings = new SettingsView(root, {
  home() {}, refresh() {}, changed: update,
  setNotificationKind(id, value) { notifications.kinds[id] = value; },
  testAlert() {
    attempts++;
    return new Promise((resolve, reject) => { accept = resolve; fail = reject; });
  },
});
update();
assert.equal(settings.test.disabled, true);
notifications.blocked = true;
update();
assert.equal(settings.test.hidden, true);
assert.match(settings.notice.textContent, /blocked/);
notifications.blocked = false;
notifications.enabled = true;
update();
assert.match(settings.notice.textContent, /All events are off/);
assert.equal(settings.test.disabled, false);
const send = () => settings.test.dispatchEvent(new Event('click'));
send();
send();
assert.equal(attempts, 1);
assert.ok(settings.test.disabled && settings.master.disabled);
assert.match(settings.notice.textContent, /Sending/);
fail('No notification service');
await new Promise(resolve => setImmediate(resolve));
assert.equal(settings.testError.textContent, 'No notification service');
const choice = settings.kindInputs.get('done');
choice.checked = true;
choice.dispatchEvent(new Event('change'));
await new Promise(resolve => setImmediate(resolve));
assert.equal(settings.testError.textContent, 'No notification service', 'preference edits do not fix delivery');
assert.doesNotMatch(settings.notice.textContent, /All events are off/);
choice.checked = false;
choice.dispatchEvent(new Event('change'));
await new Promise(resolve => setImmediate(resolve));
assert.equal(settings.test.disabled, false);
send();
accept();
await new Promise(resolve => setImmediate(resolve));
assert.equal(settings.testError.textContent, '');
assert.match(settings.notice.textContent, /Test sent/);
assert.match(settings.notice.textContent, /All events are off/);
notifications.enabled = false;
update();
assert.doesNotMatch(settings.notice.textContent, /Test sent/);
console.log('Notification test, feedback and retry checks passed');

// The browser displays the saved decision but cannot request or grant trust.
const { finishError } = await import(`${dir}/finish.js`);
const { libraryError } = await import(`${dir}/library.js`);
const denied = finishError({ code: 'workspace_untrusted' });
assert.match(denied, /bonsai trust/);
assert.match(denied, /terminal/i);
assert.match(denied, /project folder/i);
assert.ok(libraryError({ code: 'project_not_trusted' }).includes(denied));
settings.show('Project');
const find = (node, kind) => node.className === kind ? node : node.children?.map(child => find(child, kind)).find(Boolean);
assert.equal(find(root, 'settings-section-head').children[0].textContent, 'Project');
for (const trust of ['restricted', 'trusted', null]) {
  const workspace = { name: 'project', path: '/tmp/project', session_count: 0, trust };
  settings.render({ about: { workspace, limits: {} }, notifications });
  const [heading, ...fields] = settings.workspace.children;
  assert.equal(heading.children[1].textContent, trustLabel(trust));
  assert.ok(fields.every(field => field.type !== 'button'));
  assert.ok(fields.every(field => !field.textContent?.includes('Desktop')));
  assert.equal(fields.some(field => field.textContent === denied), trust !== 'trusted');
}

const {localDefaults, agentDefaults, approvalChoices, modelName} = await import(`${dir}/defaults.js`);
const policy = {levels:[{id:'ask'}, {id:'balanced'}, {id:'yolo'}, {id:'future'}]};
assert.deepEqual(approvalChoices(policy).map(([id]) => id), ['ask', 'balanced']);
const change = (key, value, project = false) => localDefaults('/one/app', {key, value, project}, storage);
change('mode', 'plan');
change('mode', 'code', true);
change('goal', true);
change('goal', false, true);
const all = change('autonomy', 'balanced');
assert.equal(agentDefaults(all, policy).autonomy, 'balanced');
assert.equal(agentDefaults(all, {levels:[{id:'ask'}]}).autonomy, 'ask');
assert.equal(agentDefaults(change('autonomy', 'yolo', true), policy).autonomy, 'ask');
assert.equal(agentDefaults(change('autonomy', null, true), policy).autonomy, 'balanced');
const second = localDefaults('/two/app', null, storage);
assert.deepEqual(second.project, {});
assert.equal(agentDefaults(second, policy).mode, 'plan');
assert.equal(agentDefaults(second, policy).goal, true);
assert.equal(agentDefaults(all, policy).mode, 'code');
assert.equal(agentDefaults(all, policy).goal, false);
assert.equal(agentDefaults(change('mode', null, true), policy).mode, 'plan');
assert.equal(agentDefaults(change('isolation', 'unknown'), policy).isolation, 'auto');
assert.equal(agentDefaults(all, policy).work_mode, null);
assert.equal(agentDefaults(change('work_mode', 'tiny', true), policy).work_mode, 'tiny');
assert.equal(agentDefaults(change('work_mode', 'huge', true), policy).work_mode, null);
const selection = {provider_id:'mock', model:'mock/test'};
assert.deepEqual(agentDefaults(change('model', selection, true), policy).model, selection);
assert.match(modelName(selection, {groups:[]}), /unavailable/);
assert.equal(modelName(selection, {groups:[{provider_id:'mock', label:'Mock',models:['mock/test']}]}), 'Mock · test');
assert.throws(() => localDefaults('', {project:true, key:'mode', value:'plan'}, storage));
console.log('Shared defaults, model availability, policy ceiling and project scope passed');
