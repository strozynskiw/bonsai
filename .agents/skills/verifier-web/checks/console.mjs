import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { renderPrompt, renderTranscript } = await import(`${dir}/view.js`);

// Exercise the real renderers, including the decision attached to each button.
class Element {
  constructor(tag) { this.tag = tag; }
  children = [];
  dataset = {};
  classList = { toggle() {} };
  append(...nodes) { this.children.push(...nodes); }
  get childElementCount() { return this.children.length; }
  addEventListener(type, handler) { this[type] = handler; }
  setAttribute(name, value) { this[name] = value; }
  querySelector() { return null; }
  insertBefore(node) { this.append(node); }
  all(tag) {
    return [...(this.tag === tag ? [this] : []), ...this.children.flatMap(n => n.all(tag))];
  }
}
globalThis.document = { createElement: tag => new Element(tag) };
const labels = nodes => nodes.map(n => n.textContent);
const request = {
  kind: 'permission', command: 'cargo test', request_id: 7,
  decisions: ['allow_once', 'allow_matching', 'allow_for_project', 'deny_for_project', 'deny'],
};
const answers = [];
const card = renderPrompt(request, (prompt, value) => answers.push([prompt, value]));
const actions = card.children.find(n => n.className === 'actions');
assert.deepEqual(labels(actions.children.filter(n => n.tag === 'button')), ['Allow once', 'Deny']);
const [more] = card.all('details');
assert.deepEqual(labels(more.all('button')), ['Allow matching', 'Always in this project', 'Never in this project']);
assert.equal(answers.length, 0);
await more.all('button')[2].click();
assert.deepEqual(answers, [[request, { kind: 'permission', decision: 'deny_for_project' }]]);
assert.ok(card.all('button').every(b => b.disabled));
for (const decisions of [['allow_once', 'deny'], ['deny'], ['allow_for_project', 'deny']]) {
  const prompt = renderPrompt({ ...request, decisions }, assert.fail);
  assert.equal(prompt.all('details').length, 0);
  assert.equal(prompt.all('button').length, decisions.length);
  const primary = prompt.all('button').filter(b => b.className.includes('primary'));
  assert.deepEqual(labels(primary), decisions.includes('allow_once') ? ['Allow once'] : []);
}

function render(item) {
  const transcript = new Element('div');
  renderTranscript(transcript, [{ ...item, key: 'one', version: 1 }], new Map());
  return transcript.children[0];
}
const result = render({ kind: 'completion', report: { status: 'completed', changed_files: [] } });
assert.deepEqual(labels(result.all('span')), ['No files changed', 'Not verified']);
assert.equal(result.all('button').length, 0);
const changed = render({ kind: 'completion', report: {
  status: 'completed', changed_files: ['a'], caveats: ['Check manually'], verification: { status: 'failed' },
} });
assert.deepEqual(labels(changed.all('span')), ['1 file changed', 'Verification failed']);
assert.deepEqual(labels(changed.all('li')), ['Check manually']);
assert.deepEqual(labels(changed.all('button')), ['Review changes']);
const command = render({ kind: 'tool', name: 'bash', args: '{"command":"cargo test"}', status: 'succeeded' });
assert.deepEqual(labels(command.all('span')), ['Terminal', '$', 'cargo test', 'Done']);
