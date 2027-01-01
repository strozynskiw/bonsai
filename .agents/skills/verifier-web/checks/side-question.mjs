// The /btw dialog: a question beside the chat, answered without a trace in it.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));

class Node {
  constructor(tag) { Object.assign(this, { tag, children: [], listeners: {}, hidden: false, value: '' }); }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  setAttribute(name, value) { this[name] = value; }
  addEventListener(name, run) { (this.listeners[name] ??= []).push(run); }
  fire(name) { for (const run of this.listeners[name] ?? []) run({}); }
  showModal() { this.open = true; }
  close() { this.open = false; this.fire('close'); }
  remove() { this.removed = true; }
  focus() {}
  all(test) { return [...(test(this) ? [this] : []), ...this.children.flatMap(c => c.all?.(test) ?? [])]; }
}
globalThis.document = {
  createElement: tag => new Node(tag), createDocumentFragment: () => new Node('#fragment'),
  createTextNode: text => Object.assign(new Node('#text'), { textContent: text }),
  addEventListener() {}, body: new Node('body'),
};
globalThis.window ??= globalThis;
const copied = [];
Object.defineProperty(globalThis, 'navigator', { value: { clipboard: { writeText: async text => { copied.push(text); } } } });
const { sideQuestion, openSideQuestion } = await import(`${dir}/side-question.js`);

// Only a message that starts with the command is one.
assert.equal(sideQuestion('/btw which port?'), 'which port?');
assert.equal(sideQuestion(' /BTW\nwhich\nport? '), 'which\nport?');
assert.equal(sideQuestion('/btw'), '');
for (const text of ['/btwice', 'so /btw what', 'btw, which port?', '']) assert.equal(sideQuestion(text), null, text);

const opened = () => document.body.children.at(-1);
const parts = dialog => {
  const named = text => dialog.all(n => n.tag === 'button').find(b => b.textContent.startsWith(text));
  const answer = dialog.all(n => String(n.className).includes('side-answer'))[0];
  return { answer, status: dialog.all(n => n.role === 'status')[0], field: dialog.all(n => n.tag === 'textarea')[0],
    form: dialog.all(n => n.tag === 'form')[0], ask: named('Ask'), copy: named('Copy') };
};

// A typed question is asked at once, and its answer can be copied as written.
{
  const asked = [];
  let returned = 0;
  await openSideQuestion({ question: 'which port?', ask: async text => { asked.push(text); return { answer: '**4096**' }; }, returnTo: () => returned++ });
  const { answer, status, copy, ask } = parts(opened());
  assert.deepEqual(asked, ['which port?']);
  assert.ok(!answer.hidden && status.hidden && !ask.disabled);
  copy.fire('click');
  await 0;
  assert.deepEqual(copied, ['**4096**']);
  opened().close();
  assert.ok(opened().removed);
  assert.equal(returned, 1);
}

// Without a question the dialog waits for one. A refusal is explained in words.
{
  let calls = 0;
  await openSideQuestion({ ask: async () => { calls++; throw { code: 'question_busy' }; } });
  const { field, form, status, answer } = parts(opened());
  assert.equal(calls, 0);
  field.value = ' why? ';
  await form.onsubmit({ preventDefault() {} });
  assert.equal(calls, 1);
  assert.match(status.textContent, /still being answered/);
  assert.ok(answer.hidden && !status.hidden);
}

// Closing gives up on an answer that is on its way.
{
  let signal;
  const pending = openSideQuestion({ question: 'slow?', ask: (_, given) => new Promise((_, fail) => {
    signal = given;
    given.addEventListener('abort', () => fail(new Error('aborted')));
  }) });
  const { status } = parts(opened());
  opened().close();
  await pending;
  assert.ok(signal.aborted);
  assert.match(status.textContent, /Waiting/);
}
console.log('side question: parsing, answer, copy, refusal and closing work');
