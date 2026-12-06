import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { choiceValue, parseChoice, isOffered, providerLabel } = await import(`${dir}/models.js`);
const { buildCommands } = await import(`${dir}/palette.js`);
const v = choiceValue('openrouter', 'anthropic/claude:beta');
assert.deepEqual(parseChoice(v), { provider_id: 'openrouter', model: 'anthropic/claude:beta' });
assert.equal(parseChoice(''), null);
assert.equal(parseChoice('[1,2]'), null);
const models = { default: { provider_id: 'a', model: 'm1' }, groups: [{ provider_id: 'a', label: 'A', models: ['m1', 'm2'] }] };
assert.ok(isOffered(models, 'a', 'm2'));
assert.ok(!isOffered(models, 'b', 'm2'));
assert.equal(providerLabel(models, 'a'), 'A');
assert.equal(providerLabel(models, 'z'), 'z');
const calls = [];
const act = { stop() {}, review() {}, focus() {}, goal() {}, editGoal() {}, newSession() {}, autonomy() {}, select() {}, home() {}, model: (p, m) => calls.push([p, m]) };
const choices = [{ provider_id: 'a', label: 'A', model: 'm1' }, { provider_id: 'a', label: 'A', model: 'm2' }];
const base = { sessions: [], autonomy: null, mac: true, models: { current: { provider_id: 'a', model: 'm1' }, choices } };
const idle = buildCommands({ ...base, session: { id: 1, readOnly: false, running: false, goal: null } }, act);
const entries = idle.filter((c) => c.group === 'Model');
assert.equal(entries.length, 2);
assert.equal(entries[0].detail, 'current');
entries[1].run();
assert.deepEqual(calls, [['a', 'm2']]);
for (const session of [{ id: 1, readOnly: true, running: false, goal: null }, { id: 1, readOnly: false, running: true, goal: null }, null]) {
  assert.equal(buildCommands({ ...base, session }, act).filter((c) => c.group === 'Model').length, 0);
}
console.log('models ok');
