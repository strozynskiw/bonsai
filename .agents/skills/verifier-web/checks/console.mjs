import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { renderPending, renderPrompt, renderTranscript } = await import(`${dir}/view.js`);

// Exercise the real renderers, including the decision attached to each button.
class Element {
  constructor(tag) { this.tag = tag; }
  children = [];
  dataset = {};
  dataset = {};
  classList = { toggle() {} };
  append(...nodes) { this.children.push(...nodes); }
  get childElementCount() { return this.children.length; }
  addEventListener(type, handler) { this[type] = handler; }
  setAttribute(name, value) { this[name] = value; }
  querySelector() { return null; }
  insertBefore(node, next) {
    node.remove?.();
    this.children.splice(next ? this.children.indexOf(next) : this.children.length, 0, node);
    node.remove = () => this.children.splice(this.children.indexOf(node), 1);
  }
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

// An unrelated prompt changing must not reset the question under review.
const container = new Element('div');
const question = { kind: 'question', request_id: 8, prompt: 'Pick', multiple: true, options: [{ label: 'A' }] };
const replies = [];
const reply = (...args) => replies.push(args);
renderPending(container, [request, question], reply, 5, 'first');
const second = container.children[1];
const [option, submit] = second.all('button');
option.click();
renderPending(container, [{ ...question }], reply, 5, 'first');
assert.equal(container.children[0], second);
assert.equal(option['aria-pressed'], 'true');
await submit.click();
assert.deepEqual(replies, [[question, { kind: 'question', choices: [0] }, 5, 'first']]);
renderPending(container, [question], reply, 5, 'next');
assert.notEqual(container.children[0], second);
assert.equal(container.all('button')[0]['aria-pressed'], 'false');
const retry = renderPrompt(question, async () => { throw new Error('offline'); });
const [, emptySubmit, dismiss] = retry.all('button');
await dismiss.click();
assert.equal(emptySubmit.disabled, true, 'a failed dismissal cannot enable an empty answer');
assert.equal(dismiss.disabled, false);

function render(item) {
  const transcript = new Element('div');
  renderTranscript(transcript, [{ ...item, key: 'one', version: 1 }], new Map());
  return transcript.children[0];
}
const earlier = paging => render({ kind: 'earlier', paging, count: 15 });
assert.equal(earlier('').textContent, 'Show earlier messages (15 more)');
assert.equal(earlier('loading').disabled, true);
assert.equal(earlier('failed').disabled, false);
assert.match(earlier('failed').textContent, /Retry loading earlier/);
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
