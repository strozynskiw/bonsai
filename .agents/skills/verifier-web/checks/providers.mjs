import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { providerError } = await import(`${dir}/providers.js`);
assert.match(providerError({ code: 'scope_denied' }), /operator token/);
assert.match(providerError({ code: 'unauthorized' }), /expired/);
assert.equal(providerError({ code: 'provider_setup_failed', detail: 'Enter an API key.' }), 'Enter an API key.');
assert.ok(!providerError({ detail: 'secret-diagnostic' }).includes('secret-diagnostic'));

// The identical renderer is injected into desktop startup and imported by Settings.
class Node {
  children = [];
  value = '';
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  setAttribute(name, value) { this[name] = value; }
}
const oldDocument = globalThis.document;
const oldOption = globalThis.Option;
globalThis.document = { createElement: () => new Node() };
globalThis.Option = class { constructor(label, id) { this.label = label; this.value = id; } };
try {
  const root = new Node();
  const schema = { fields: [
    { id: 'key', label: 'API key', kind: 'password', value: '', required: true },
    { id: 'endpoint', label: 'Endpoint URL', kind: 'url', value: 'http://localhost:11434/v1', required: true },
    { id: 'context_window', label: 'Context window', kind: 'number', value: '64000', required: false, min: 1, max: 4294967295 },
    { id: 'persistence', label: 'Credential storage', kind: 'select', value: 'session', required: true,
      options: [{ id: 'file', label: 'Protected file' }, { id: 'session', label: 'Until server closes' }] },
  ] };
  const editor = globalThis.BonsaiProviderFields(root, schema);
  assert.equal(root.children.length, 4);
  assert.equal(editor.inputs.get('key').type, 'password');
  assert.equal(editor.inputs.get('key').required, true);
  assert.equal(editor.inputs.get('context_window').min, '1');
  assert.equal(editor.inputs.get('context_window').max, '4294967295');
  assert.equal(editor.inputs.get('persistence').children.length, 2);
  editor.inputs.get('key').value = 'synthetic-only';
  const values = editor.values();
  assert.deepEqual(values, { key: 'synthetic-only', endpoint: 'http://localhost:11434/v1', context_window: 64000, persistence: 'session' });
  editor.clearSecrets(values);
  assert.equal(editor.inputs.get('key').value, '');
  assert.equal(values.key, '');
  assert.equal(values.persistence, 'session');
  editor.inputs.get('context_window').value = '';
  assert.equal(editor.values().context_window, null);
  globalThis.BonsaiProviderFields(root, { fields: [] });
  assert.equal(root.children.length, 0);
} finally { globalThis.document = oldDocument; globalThis.Option = oldOption; }
