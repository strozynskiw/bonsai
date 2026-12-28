// The card above the message box: one request at a time, buttons that stay
// where they are, and no early click on a card that just changed.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));

class Element {
  constructor(tag) { this.tag = tag; }
  children = []; dataset = {}; style = {}; listeners = []; className = ''; hidden = false;
  classList = { toggle() {}, add() {}, remove() {} };
  setAttribute(name, value) { this[name] = value; }
  removeAttribute(name) { delete this[name]; }
  addEventListener(type, run, capture = false) { this.listeners.push({ type, run, capture: capture === true }); }
  adopt(nodes) { for (const n of nodes) if (n instanceof Element) { n.remove(); n.parentElement = this; } return nodes; }
  append(...nodes) { this.children.push(...this.adopt(nodes)); }
  prepend(...nodes) { this.children.unshift(...this.adopt(nodes)); }
  replaceChildren(...nodes) {
    if (this !== document.activeElement && this.contains(document.activeElement)) document.activeElement = document.body;
    this.children = [];
    this.append(...nodes);
  }
  insertBefore(node, next) { this.adopt([node]); this.children.splice(next ? this.children.indexOf(next) : this.children.length, 0, node); }
  remove() {
    const siblings = this.parentElement?.children;
    if (!siblings) return;
    if (this.contains(document.activeElement)) document.activeElement = document.body;
    siblings.splice(siblings.indexOf(this), 1);
    this.parentElement = null;
  }
  contains(node) { return node === this || this.children.some(n => n instanceof Element && n.contains(node)); }
  matches(selector) {
    if (selector === 'button:not(:disabled)') return this.tag === 'button' && !this.disabled;
    if (selector === '[aria-current="true"]') return this['aria-current'] === 'true';
    return selector.startsWith('.') ? this.className.split(' ').includes(selector.slice(1)) : this.tag === selector;
  }
  querySelectorAll(selector) { return this.children.filter(n => n instanceof Element).flatMap(n => [...(n.matches(selector) ? [n] : []), ...n.querySelectorAll(selector)]); }
  querySelector(selector) { return this.querySelectorAll(selector)[0] ?? null; }
  closest(selector) { return this.matches(selector) ? this : this.parentElement?.closest(selector) ?? null; }
  focus() { if (!this.hidden) document.activeElement = this; }
  // Capture runs from the outside in, then the target and its parents.
  fire(type, extra = {}) {
    const path = [];
    for (let node = this; node; node = node.parentElement) path.push(node);
    let stopped = false;
    const event = { type, target: this, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; }, stopPropagation() { stopped = true; }, ...extra };
    const results = [];
    for (const [nodes, capture] of [[path.toReversed(), true], [path, false]]) {
      for (const node of nodes) {
        if (stopped) break;
        for (const l of node.listeners) if (l.type === type && l.capture === capture) results.push(l.run.call(node, event));
      }
    }
    return Promise.all(results);
  }
  click(detail = 1) { return this.disabled ? Promise.resolve([]) : this.fire('click', { detail }); }
}
globalThis.document = { createElement: tag => new Element(tag), createTextNode: text => text };
document.body = new Element('body');
document.activeElement = document.body;

const { ApprovalDeck, SETTLE_MS } = await import(`${dir}/approvals.js`);
const { PromptResponses } = await import(`${dir}/responses.js`);

const ask = (id, command) => ({ kind: 'permission', request_id: id, command, scope: 'command', decisions: ['allow_once', 'deny'] });
const box = new Element('section'), cards = new Element('div'), list = new Element('ul'), message = new Element('textarea');
box.append(cards, list);
document.body.append(box, message);
let clock = 10_000;
const answers = [];
let deliver = async () => {};
const deck = new ApprovalDeck({ box, cards, list, leave: () => message.focus(), now: () => clock });
const responses = new PromptResponses();
const show = (requests, session = 5, run = 'run') =>
  deck.render(requests, async (request, value) => { await deliver(); answers.push([request.request_id, value.decision]); }, session, run, responses);
const front = () => cards.children.filter(card => !card.hidden);
const press = (text, detail) => front()[0].querySelectorAll('button').find(b => b.textContent === text).click(detail);
const rows = () => list.children.map(item => item.children[0].children.map(n => n.textContent));
const settle = () => { clock += SETTLE_MS; };

const [a, b, c] = [ask(1, 'npm test'), ask(2, 'git push'), ask(3, 'rm notes.txt')];
show([a]);
assert.equal(box.hidden, false);
assert.equal(front().length, 1);
assert.equal(list.hidden, true, 'one request needs no list');
const attention = () => front()[0].querySelector('.attention-label')?.textContent || '';
assert.equal(attention(), '', 'do not repeat the tool status inside one request');

// A click aimed at whatever stood there before is dropped.
await press('Allow once');
assert.deepEqual(answers, []);
settle();

// More requests arrive: the open card stays and so does its position.
const open = front()[0];
box.scrollTop = 73;
show([a, b, c]);
assert.equal(attention(), '3 waiting');
assert.equal(box.scrollTop, 73, 'keep reading the same request as others arrive');
assert.equal(front()[0], open, 'a new request never replaces the open one');
assert.equal(list.hidden, false);
assert.deepEqual(rows().map(row => row[0]), ['>', '', '']);
await press('Allow once');
assert.deepEqual(answers, [], 'the list moved the buttons, so wait again');
settle();

await press('Allow once');
assert.deepEqual(answers, [[1, 'allow_once']]);
show([b, c]);
assert.equal(box.scrollTop, 0, 'start each request at its own heading');
assert.deepEqual(rows().map(row => row[0]), ['✓', '>', ''], 'answered rows stay, so nothing shifts');
assert.equal(rows()[0][2], 'Allowed once');
assert.equal(list.children[0].children[0].disabled, true);
await press('Allow once');
assert.equal(answers.length, 1, 'a double click cannot answer the next request');
settle();

// Any waiting request can be picked, with the mouse or the arrow keys.
await list.children[2].children[0].click();
assert.deepEqual(rows().map(row => row[0]), ['✓', '', '>']);
assert.equal(document.activeElement, list.children[2].children[0]);
await document.activeElement.fire('keydown', { key: 'ArrowUp' });
assert.equal(document.activeElement, list.children[1].children[0]);
await document.activeElement.fire('keydown', { key: 'ArrowUp' });
assert.equal(document.activeElement, list.children[1].children[0], 'answered rows are skipped');

// A failed answer keeps the request.
settle();
deliver = async () => { throw new Error('offline'); };
await press('Deny');
assert.equal(answers.length, 1);
assert.deepEqual(rows().map(row => row[0]), ['✓', '', '>']);
deliver = async () => {};

// Answered elsewhere: the next one comes up and focus never lands on a decision.
front()[0].querySelectorAll('button')[0].focus();
show([b]);
assert.equal(rows()[2][2], 'Closed');
assert.equal(front().length, 1);
assert.equal(document.activeElement, front()[0]);
// A late mouse click is dropped, but a keyboard or screen reader press names
// its button and must not be lost.
await press('Deny');
assert.equal(answers.length, 1);
await press('Deny', 0);
assert.deepEqual(answers.at(-1), [2, 'deny']);
show([]);
assert.equal(box.hidden, true);
assert.equal(document.activeElement, message, 'then back to the message box');

// The list names the file, not the internal form of the request.
{
  const { promptBrief } = await import(`${dir}/view.js`);
  const edit = { ...ask(9, 'write: "src/my file.py" [workspace-write]\n\n[Diff preview] +2 -0\n+a'), scope: 'files' };
  assert.deepEqual(promptBrief(edit), { kind: 'Edit', text: 'src/my file.py' });
  const read = { ...ask(9, 'read: ".env" [credential-read]'), scope: 'file_read' };
  assert.deepEqual(promptBrief(read), { kind: 'Read', text: '.env' });
  assert.deepEqual(promptBrief(ask(9, 'npm test\nnpm run lint')), { kind: 'Command', text: 'npm test' });
}

// Another chat or run starts a new list.
show([a, b]);
show([a], 6);
assert.equal(deck.rows.length, 1);
assert.equal(list.hidden, true);
console.log('approval checks passed');
