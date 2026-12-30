import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { readFile } from 'node:fs/promises';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { modelChoices, isOffered, sessionSelection, pickerLabel, modelSupportsImages } = await import(`${dir}/models.js`);
const { buildCommands, filterCommands } = await import(`${dir}/palette.js`);
const models = { default: { provider_id: 'a', model: 'm1' }, groups: [{ provider_id: 'a', label: 'A', models: ['m1', 'm2'] }] };
const imageModels = {default:{provider_id:'a',model:'m1'}, groups:[
  {provider_id:'a',models:['m1','m2'],capabilities:{m1:{supports_images:false},m2:{supports_images:true}}},
  {provider_id:'b',models:['m1'],capabilities:{m1:{supports_images:true}}},
]};
assert.equal(modelSupportsImages(imageModels), false);
assert.equal(modelSupportsImages(imageModels, {provider_id:'a',model:'m2'}), true);
assert.equal(modelSupportsImages(imageModels, {provider_id:'b',model:'m1'}), true);
assert.equal(modelSupportsImages(models), undefined, 'missing metadata stays unknown');
assert.equal(modelSupportsImages(null), undefined);
assert.equal(modelSupportsImages(imageModels, {provider_id:'a',model:'missing'}), undefined);
assert.ok(isOffered(models, 'a', 'm2'));
assert.ok(!isOffered(models, 'b', 'm2'));
const aliasModels = {groups:[{provider_id:'local',label:'Local',models:['local/Friendly']}]};
const local = new Set(aliasModels.groups[0].models);
assert.equal(pickerLabel('local', 'local/Friendly', local), 'Friendly');
assert.equal(pickerLabel('local', 'vendor/Friendly', local), 'vendor/Friendly');
assert.equal(pickerLabel('local', 'local/vendor/model', local), 'vendor/model');
assert.equal(pickerLabel('local', 'local/Friendly', new Set([...local, 'Friendly'])), 'local/Friendly', 'avoid ambiguous options');
const contract = JSON.parse(await readFile(new URL('../../../../docs/server-contract.json', import.meta.url), 'utf8'));
assert.deepEqual(sessionSelection(contract.session_model_selection), {provider_id:'openai-compatible',model:'openai-compatible/mock-model'}, 'the picker consumes the published selection projection');
const resolved = sessionSelection({provider_id:'local',model:'vendor/wire:2026',model_choice:'local/Friendly'});
assert.deepEqual(resolved, {provider_id:'local',model:'local/Friendly'});
assert.ok(isOffered(aliasModels, resolved.provider_id, resolved.model));
const unavailable = sessionSelection({provider_id:'local',model:'retired/model',model_choice:null});
assert.equal(unavailable.model, 'retired/model', 'unavailable ids stay visible instead of selecting another model');
assert.equal(isOffered(aliasModels, unavailable.provider_id, unavailable.model), false);
assert.deepEqual(sessionSelection({provider_id:'local',model:'legacy-raw'}), {provider_id:'local',model:'legacy-raw'}, 'older server snapshots keep their exact selection');
assert.equal(sessionSelection({id:1}), null);
assert.equal(sessionSelection(null), null);
const calls = [];
const act = { stop() {}, review() {}, focus() {}, goal() {}, editGoal() {}, newSession() {}, autonomy() {}, select() {}, home() {}, model: (p, m) => calls.push([p, m]) };
const choices = [{ provider_id: 'a', label: 'A', model: 'm1' }, { provider_id: 'a', label: 'A', model: 'm2' }];
const base = { sessions: [], autonomy: null, mac: true, models: { current: { provider_id: 'a', model: 'm1' }, choices } };
const idle = buildCommands({ ...base, session: { id: 1, readOnly: false, running: false, goal: null } }, act);
const entries = idle.filter((c) => c.group === 'Model');
assert.equal(entries.length, 2);
assert.equal(entries[0].detail, 'current · A');
entries[1].run();
assert.deepEqual(calls, [['a', 'm2']]);
const aliasCommands = buildCommands({...base,session:{id:1,readOnly:false,running:false,goal:null},models:{current:resolved,choices:[{provider_id:'local',label:'Local',model:'local/Friendly'}]}},act);
const currentAlias = aliasCommands.find(command => command.group === 'Model');
assert.equal(currentAlias.detail, 'current · Local', 'the palette and picker agree on the catalog-backed choice');
currentAlias.run();
assert.deepEqual(calls, [['a', 'm2']], 'choosing the current alias target never reloads the session');
for (const session of [{ id: 1, readOnly: true, running: false, goal: null }, { id: 1, readOnly: false, running: true, goal: null }, null]) {
  assert.equal(buildCommands({ ...base, session }, act).filter((c) => c.group === 'Model').length, 0);
}
const grouped = [
  {group:'Local', label:'prefix/chat'}, {group:'Local', label:'chat-large'},
  {group:'Cloud', label:'chat'}, {group:'Cloud', label:'other'}
];
assert.deepEqual(filterCommands(grouped, 'chat', true), grouped.slice(0,3));
assert.deepEqual(filterCommands(grouped, 'LOCAL chat', true), grouped.slice(0,2));
assert.deepEqual(filterCommands(grouped, 'nonexistent', true), []);

const chosen = [];
const options = modelChoices({groups:[
  {provider_id:'a', label:'First', models:['a/chat', 'chat', 'a/vendor/name:beta']},
  {provider_id:'b', label:'Second', models:['b/chat']},
]}, {provider_id:'b',model:'b/chat'}, choice => chosen.push(choice));
assert.deepEqual(options.map(c => c.label), ['a/chat', 'chat', 'vendor/name:beta', 'chat']);
const matches = filterCommands(options, 'second chat', true);
assert.equal(matches.length, 1);
assert.equal(matches[0].detail, 'current');
matches[0].run();
options[2].run();
assert.deepEqual(chosen, [{provider_id:'b',model:'b/chat'}, {provider_id:'a',model:'a/vendor/name:beta'}]);
console.log('models ok');
