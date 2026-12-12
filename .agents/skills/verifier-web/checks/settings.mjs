import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { parseRoute, routePath } = await import(`${dir}/route.js`);
const { normalizeDensity, loadDensity, saveDensity, loadTextSize, saveTextSize, trustLabel, limitRows, settingsError } = await import(`${dir}/settings.js`);
const route = { session: null, review: false, plan: false, settings: true };
assert.deepEqual(parseRoute('/settings'), route);
assert.equal(routePath(route), '/settings');
assert.deepEqual(parseRoute('/settings/providers'), { session: null, review: false, plan: false });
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
assert.deepEqual(limitRows({ agents: 3, loaded: 2, daily_cost_micros: null, idle_policy: 'on_demand' }), [
  ['Concurrent agents', '3'], ['Loaded agents', '2'], ['Daily cost cap', 'No global cap'], ['Idle agents', 'Released when a slot is needed'],
]);
assert.equal(limitRows({ daily_cost_micros: -1 })[2][1], 'Not reported');
assert.equal(limitRows({ daily_cost_micros: 10_000_000 })[2][1], '$10.00');
assert.ok(limitRows().every(([, value]) => value === 'Not reported'));
assert.match(settingsError('scope_denied'), /workspace-wide read token/);
assert.match(settingsError('unauthorized'), /Reload/);
assert.match(settingsError('network'), /Refresh/);
console.log('settings checks passed');
