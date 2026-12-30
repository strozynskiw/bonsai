import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));

// Just enough DOM for the renderer: elements, fragments, text, append/remove.
class Node {
  constructor(tag) { this.tag = tag; this.childNodes = []; this.parent = null; this.className = ''; this._text = ''; }
  append(...items) {
    for (const item of items) {
      const nodes = item instanceof Fragment ? item.childNodes.splice(0) : [typeof item === 'string' ? new Text(item) : item];
      for (const n of nodes) { n.parent = this; this.childNodes.push(n); }
    }
  }
  remove() { if (this.parent) this.parent.childNodes.splice(this.parent.childNodes.indexOf(this), 1); this.parent = null; }
  replaceChildren() { this.childNodes = []; }
  get firstChild() { return this.childNodes[0]; }
  get lastChild() { return this.childNodes.at(-1); }
  setAttribute(name, value) { this[name] = value; }
  addEventListener(name, callback) { this[name] = callback; }
  set textContent(v) { this.childNodes = [new Text(String(v))]; }
  get textContent() { return this.childNodes.map((n) => n.textContent).join(''); }
}
class Text extends Node {
  constructor(t) { super('#text'); this._text = t; }
  get textContent() { return this._text; }
  get length() { return this._text.length; }
  appendData(chunk) { this._text += chunk; }
  deleteData(start, count) { this._text = this._text.slice(0, start) + this._text.slice(start + count); }
}
class Fragment extends Node { constructor() { super('#fragment'); } }
globalThis.document = { createElement: (tag) => new Node(tag), createDocumentFragment: () => new Fragment(), createTextNode: (text) => new Text(text) };

const { markdownBlocks: blocks, renderMarkdown, patchMarkdown } = await import(`${dir}/markdown.js`);
const markdownBlocks = source => Array.from(blocks(source), block => block.src);
const tags = (node) => node.childNodes.map((n) => n.tag);

// Blocks split at blank lines, never inside a fence.
assert.deepEqual(markdownBlocks('a\nb\n\n- x\n\n```\n1\n\n2\n```\nc'), ['a\nb', '- x', '```\n1\n\n2\n```', 'c']);
// An unterminated fence runs to the end (a reply still streaming its code).
assert.deepEqual(markdownBlocks('p\n\n```rust\nfn a() {}\n\nfn b() {}'), ['p', '```rust\nfn a() {}\n\nfn b() {}']);

// Fence lines with an info string after the language, or four backticks,
// used to loop forever. They must render as code.
for (const fence of ['```rust title="a.rs"', '````', '```js {1,3}']) {
  const out = renderMarkdown(`${fence}\nlet x = 1;\n${fence.startsWith('````') ? '````' : '```'}\nafter`);
  assert.deepEqual(tags(out), ['pre', 'p'], fence);
  assert.equal(out.childNodes[0].textContent, 'let x = 1;');
}
// A whole line of ```inline``` stays a paragraph.
assert.deepEqual(tags(renderMarkdown('```x``` y')), ['p']);

// Headings interrupt paragraphs, retain inline formatting and keep HTML inert.
// Models often put a file name in bold code.
const nested = renderMarkdown('**`shop/checkout.py:12`** and *`x`*').firstChild;
assert.deepEqual(tags(nested), ['strong', '#text', 'em']);
assert.deepEqual(tags(nested.childNodes[0]), ['code']);
assert.equal(nested.textContent, 'shop/checkout.py:12 and x');

const headings = renderMarkdown('Before\n## Workspace **checked** ##\nAfter\n###### `<script>`\n#nospace\n####### too many');
assert.deepEqual(tags(headings), ['p', 'h2', 'p', 'h6', 'p']);
assert.equal(headings.childNodes[1].textContent, 'Workspace checked');
assert.equal(headings.childNodes[3].textContent, '<script>');
assert.match(headings.childNodes[4].textContent, /#nospace\n####### too many/);
assert.deepEqual(tags(renderMarkdown('```md\n## Code, not a heading\n```')), ['pre']);
// Plan selections still map visible heading text to the original source bytes.
const source = 'Intro\n## Workspace **checked** ##\nAfter';
const mapped = [];
renderMarkdown(source, (node, offset) => mapped.push([node.textContent, offset]));
for (const [text, offset] of mapped) assert.equal(source.slice(offset, offset + text.length), text);
assert.ok(mapped.some(([text, offset]) => text === 'checked' && offset === source.indexOf('checked')));

// Streaming: only the last block is rebuilt; finished blocks keep their nodes.
const body = document.createElement('div');
patchMarkdown(body, 'First paragraph.\n\nSecond');
const first = body.childNodes[0];
patchMarkdown(body, 'First paragraph.\n\nSecond grows\n\n- item');
assert.equal(body.childNodes[0], first, 'a finished block is not re-rendered');
assert.deepEqual(tags(body), ['p', 'p', 'ul']);
assert.equal(body.childNodes[1].textContent, 'Second grows');
// Matches a one-shot render of the same text.
assert.deepEqual(tags(body), tags(renderMarkdown('First paragraph.\n\nSecond grows\n\n- item')));

// Nested items must not renumber the eleven steps.
const procedure = [
  '1. Install', '   - one', '   - two', '     4. **nested**', '2. Test', '   * three',
  ...Array.from({ length: 9 }, (_, i) => (i + 3) + '. Step')
].join('\n');
const steps = renderMarkdown(procedure).firstChild;
assert.equal(steps.tag, 'ol');
assert.equal(steps.childNodes.length, 11);
assert.equal(steps.firstChild.lastChild.tag, 'ul');
assert.deepEqual(tags(steps.firstChild.lastChild), ['li', 'li']);
const inner = steps.firstChild.lastChild.lastChild.lastChild;
assert.equal(inner.tag, 'ol');
assert.equal(inner.start, 4);
assert.equal(inner.firstChild.firstChild.tag, 'strong');
assert.equal(steps.childNodes[1].lastChild.tag, 'ul');
const split = renderMarkdown('3. Three\n\nDetails\n4. Four\n~~~\n- raw\n~~~\n5. Five\n- next\n+ more');
assert.deepEqual(tags(split), ['ol', 'p', 'ol', 'pre', 'ol', 'ul']);
assert.deepEqual(split.childNodes.filter(n => n.tag === 'ol').map(n => n.start), [3, 4, 5]);
assert.equal(split.childNodes[3].textContent, '- raw');
assert.equal(split.lastChild.childNodes.length, 2);
const rich = 'Steps\n- [x] **done**\n  - [ ] check\n> note\n> *more*\n---\nAfter';
const locations = [];
const blocksOut = renderMarkdown(rich, (n, start) => locations.push([n.textContent, start]));
assert.deepEqual(tags(blocksOut), ['p', 'ul', 'blockquote', 'hr', 'p']);
const done = blocksOut.childNodes[1].firstChild;
assert.equal(done.firstChild.tag, 'span', 'Plan fields can sit inside buttons');
assert.equal(done.firstChild.textContent, '☑');
assert.equal(done.firstChild['aria-label'], 'Completed');
assert.equal(done.lastChild.firstChild.firstChild.textContent, '☐');
assert.equal(done.lastChild.firstChild.firstChild['aria-label'], 'Incomplete');
assert.equal(blocksOut.childNodes[2].lastChild.tag, 'em');
for (const [value, start] of locations) assert.equal(rich.slice(start, start + value.length), value);
assert.deepEqual(locations.map(([value]) => value.trim()).filter(Boolean), ['Steps', 'done', 'check', 'note', 'more', 'After']);
const shape = node => [node.tag, node.start, node.value, node.textContent, node.childNodes.map(shape)];
for (const answer of [procedure, rich, '4. Four\n\n  - item\n\n5. Five']) {
  const incremental = new Node('div');
  for (let i = 1; i <= answer.length; i++) {
    const part = 'Intro\n\n' + answer.slice(0, i);
    patchMarkdown(incremental, part);
    assert.deepEqual(incremental.childNodes.map(shape), renderMarkdown(part).childNodes.map(shape));
  }
}

// Keep list levels across blank lines. A new ordered list can start
// anywhere, including zero, and an explicit later step may skip ahead.
const loose = renderMarkdown('0. Context\n\n   - Detail\n\n2. Test\n7. Finish');
assert.deepEqual(tags(loose), ['ol']);
assert.equal(loose.firstChild.start, 0);
assert.deepEqual(tags(loose.firstChild), ['li', 'li', 'li']);
assert.equal(loose.firstChild.firstChild.lastChild.tag, 'ul');
assert.equal(loose.firstChild.lastChild.value, 7);
assert.deepEqual(tags(renderMarkdown('1. Test\n\nNew paragraph\n- Fast')), ['ol', 'p', 'ul']);
assert.deepEqual(tags(renderMarkdown('---\n***\n___\n~~~\n> raw\n~~~')), ['hr', 'hr', 'hr', 'pre']);

// Tables interrupt paragraphs. Inline formatting, pipes inside code, escaped
// pipes, untrusted markup and the Plan source map all survive.
const tableSource = 'Results\n| Check | Result | Count |\n| --- | :---: | ---: |\n' +
  '| `a|b` | **ok** | 12 |\n| c\\|d | <script> | 0 |\nAfter';
const cells = [];
const result = renderMarkdown(tableSource, (node, start) => cells.push([node.textContent, start]));
assert.deepEqual(tags(result), ['p','div','p']);
const table = result.childNodes[1].childNodes[0];
assert.equal(table.tag, 'table');
assert.deepEqual(tags(table), ['thead','tbody']);
const header = table.childNodes[0].childNodes[0];
assert.deepEqual(tags(header), ['th','th','th']);
assert.ok(header.childNodes.every(th => th.scope === 'col'));
const [row, second] = table.childNodes[1].childNodes;
assert.deepEqual(row.childNodes.map(n => n.className), ['', 'center', 'right']);
assert.deepEqual(row.childNodes.map(n => n.textContent), ['a|b','ok','12']);
assert.deepEqual(tags(row.childNodes[1]), ['strong']);
assert.deepEqual(second.childNodes.map(n => n.textContent), ['c|d','<script>','0']);
assert.deepEqual(tags(second.childNodes[1]), ['#text']);
for (const [text, start] of cells) assert.equal(tableSource.slice(start, start + text.length), text);
assert.deepEqual(tags(renderMarkdown('Key | Value\n--- | ---\na | b')), ['div']);
assert.deepEqual(tags(renderMarkdown('Key | Value\n--- | --- | ---\na | b')), ['p']);
assert.deepEqual(tags(renderMarkdown('Key | Value\n--- | ---\na | b | extra')), ['div', 'p']);
assert.deepEqual(tags(renderMarkdown('a|'.repeat(1000) + '\n' + '-|'.repeat(1000))), ['p']);
assert.deepEqual(tags(renderMarkdown('~~~md\n' + tableSource + '\n~~~')), ['pre']);
assert.equal(renderMarkdown('one \\| two').textContent, 'one \\| two');
assert.equal(renderMarkdown('````md\n```\n\n~~~\n````').childNodes[0].textContent, '```\n\n~~~');

// Only closed, recognized code gets syntax cues. Keep untrusted input as
// text, including apparent tags. Long or unfamiliar snippets remain plain.
const sample = (name, body) => {
  const view = new Node('div');
  patchMarkdown(view, '~~~' + name + '\n' + body + '\n~~~');
  const code = view.firstChild.lastChild.firstChild;
  assert.equal(code.textContent, body);
  return code.childNodes;
};
const demo = 'def run():\n    return ["-m", \'<script>\', "--help"]';
const decorated = sample('python', demo);
assert.ok(decorated.some(node => node.className === 'keyword' && node.textContent === 'return'));
assert.ok(decorated.some(node => node.className.startsWith('literal') && node.textContent === "'<script>'"));
assert.ok(decorated.every(node => node.tag === '#text' || node.tag === 'span'));
assert.deepEqual(sample('sh', 'python -m unittest -v').filter(node => node.className === 'short').map(node => node.textContent), ['-m', '-v']);
const unusual = sample('python', '["\\t", "\t\t\t\t\t\t", "漢字漢字漢字漢字漢字", "--dry-run", "' + 'x'.repeat(90) + '"]');
assert.deepEqual(unusual.filter(n => n.className.includes('short')).map(n => n.textContent), ['"--dry-run"']);
const options = sample('bash', 'check --dry-run --very-long-argument -v');
assert.deepEqual(options.filter(n => n.className === 'short').map(n => n.textContent), ['--dry-run', '-v']);
assert.equal(sample('custom', demo).length, 1);
assert.equal(sample('js', 'let x;'.repeat(5000)).length, 1);
assert.equal(sample('rust', 'fn '.repeat(4000)).length, 1);
const reading = new Node('div');
patchMarkdown(reading, '~~~python\n' + demo);
const sameText = reading.firstChild.lastChild.firstChild.firstChild;
assert.equal(sameText.textContent, demo);
globalThis.getSelection = () => ({containsNode: node => node === sameText});
patchMarkdown(reading, '~~~python\n' + demo + '\n~~~');
assert.equal(sameText.textContent, demo, 'closing the fence must preserve a selection');
delete globalThis.getSelection;

// A phone starts wrapped, then respects the reader's choice while streaming.
globalThis.matchMedia = query => ({ matches: query === '(max-width: 600px)' });
const narrow = document.createElement('div');
patchMarkdown(narrow, '```js\nfoo');
const narrowToggle = narrow.firstChild.firstChild.childNodes[2];
assert.equal(narrowToggle.ariaPressed, 'true');
narrowToggle.click();
patchMarkdown(narrow, '```js\nfoo.bar()\n```');
assert.equal(narrow.firstChild.firstChild.childNodes[2], narrowToggle);
assert.equal(narrowToggle.ariaPressed, 'false');
delete globalThis.matchMedia;

// Copy exactly the code. Later streamed prose must keep the same button,
// horizontal scroll position and live feedback.
const chat = document.createElement('div');
const snippet = '```python title=sample.py\n    x = "<img>"\n\n\tprint(x)';
patchMarkdown(chat, snippet);
assert.equal(chat.childNodes[0].className, 'snippet incomplete');
const pane = chat.firstChild;
const snippetText = pane.lastChild.firstChild.firstChild;
const wrap = pane.firstChild.childNodes[2];
assert.equal(wrap.textContent, 'Wrap lines');
assert.equal(wrap.ariaPressed, 'true');
wrap.click();
assert.equal(wrap.ariaPressed, 'false');
pane.lastChild.scrollLeft = 128;
patchMarkdown(chat, snippet + '\n`');
assert.equal(snippetText.textContent, '    x = "<img>"\n\n\tprint(x)\n`');
patchMarkdown(chat, snippet + '\n```');
const box = chat.childNodes[0];
assert.equal(box, pane);
assert.equal(box.lastChild.scrollLeft, 128);
assert.equal(box.lastChild.firstChild.firstChild, snippetText);
assert.equal(box.className, 'snippet');
const [bar, pre] = box.childNodes;
assert.deepEqual(tags(bar), ['span','span','button','button']);
const [lang, status, toggle, copy] = bar.childNodes;
assert.equal(toggle, wrap);
assert.equal(toggle.ariaPressed, 'false');
assert.equal(lang.textContent, 'python');
assert.equal(status.role, 'status');
assert.equal(copy.textContent, 'Copy code');
assert.equal(copy.type, 'button');
assert.equal(pre.tabIndex, 0);
assert.deepEqual(tags(pre), ['code']);
patchMarkdown(chat, snippet + '\n```\nAfter');
assert.equal(chat.childNodes[0], box);
const writes = [];
Object.defineProperty(globalThis, 'navigator', {configurable:true, value:{ clipboard: {
  writeText: async text => { writes.push(text); },
}}});
let selected;
globalThis.window = { getSelection: () => ({selectAllChildren: node => { selected = node; }}) };
globalThis.setTimeout = () => 1;
assert.equal(writes.length, 0);
await copy.click();
assert.deepEqual(writes, ['    x = "<img>"\n\n\tprint(x)']);
toggle.click();
assert.equal(toggle.ariaPressed, 'true');
assert.equal(status.textContent, 'Copied');
const stream = new Node('div');
const start = 'Intro\r\n~~~~js\r\nconst answer = ';
patchMarkdown(stream, start);
const toolbar = stream.lastChild.firstChild;
await toolbar.lastChild.click();
patchMarkdown(stream, start + '42;\r\n~~~~\r\nNext');
assert.equal(stream.childNodes[1].firstChild, toolbar);
assert.equal(writes.at(-1), 'const answer = ');
assert.equal(toolbar.childNodes[1].textContent, 'Copied so far');
await toolbar.lastChild.click();
assert.equal(writes.at(-1), 'const answer = 42;');
assert.equal(toolbar.childNodes[1].textContent, 'Copied');
pre.isConnected = true;
navigator.clipboard.writeText = async () => { throw new Error('denied'); };
await copy.click();
assert.equal(selected, pre);
assert.match(status.textContent, /system Copy/);
selected = null;
pre.isConnected = false;
delete navigator.clipboard;
await copy.click();
assert.equal(selected, null, 'a stale copy cannot change another chat selection');
patchMarkdown(chat, '~~~<script>\nfoo\n~~~');
assert.equal(chat.childNodes[0].childNodes[0].childNodes[0].textContent, 'Code');
assert.equal(chat.childNodes.length, 1, 'a replacement removes the old reply');

// Each partial reply must agree with a single render, including a closing
// fence which becomes code again when the next character arrives.
const tree = n => [n.tag, n.className, n.tag === '#text' ? n.textContent : n.childNodes.map(tree)];
for (const source of [
  'Intro\n```js\nlet α = "🌱";\n```x\n```\nDone',
  'a\r\n\r\n  ~~~~ts\r\n~~~\r\n\r\n  ~~~~~  \r\n# Title',
  '```\n\n```\n```python\nx\n```\n\n' + tableSource,
  'before\n```x``` y\n\n- after\n- **more**\n\n## heading',
]) {
  const live = new Node('div');
  for (let i = 0; i <= source.length; i++) {
    const full = new Node('div');
    const prefix = source.slice(0, i);
    patchMarkdown(live, prefix);
    patchMarkdown(full, prefix);
    assert.deepEqual(tree(live), tree(full), prefix);
  }
  const normalized = source.replace(/\r\n?/g, '\n');
  renderMarkdown(source, (node, offset) => {
    assert.equal(normalized.slice(offset, offset + node.length), node.textContent);
  });
}

// The snapshot can replace a previously streamed reply, including a fence
// with live clipboard status. Quote the current source, even mid-stream.
{
  const { quotedReply } = await import(`${dir}/markdown.js`);
  globalThis.getSelection = () => null;
  assert.equal(quotedReply(chat), '~~~<script>\nfoo\n~~~');
  assert.equal(quotedReply(stream), (start + '42;\r\n~~~~\r\nNext').replaceAll('\r\n', '\n'));
  const replaced = new Node('div');
  patchMarkdown(replaced, 'old');
  patchMarkdown(replaced, 'new\n\n```py\n  print(');
  assert.equal(quotedReply(replaced), 'new\n\n```py\n  print(');
  patchMarkdown(replaced, '');
  assert.equal(quotedReply(replaced), '');
  delete globalThis.getSelection;
}
