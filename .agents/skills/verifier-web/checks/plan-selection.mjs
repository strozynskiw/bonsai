import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { sourceSelection, selectionLabel, selectionError, renderPlanText, selectionFromRange } = await import(`${dir}/plan-selection.js`);

const target = { kind: 'section_body', index: 0 };
assert.equal(sourceSelection(1, target, '🦀', 0, 1), null);
assert.equal(sourceSelection(1, target, '🦀', 1, 2), null);
assert.equal(sourceSelection(1, target, '  ', 0, 2), null);
assert.equal(sourceSelection(1, target, 'x', -1, 1), null);
assert.equal(sourceSelection(1, target, 'x', 0, 2), null);
assert.equal(sourceSelection(1, target, 'x'.repeat(4097), 0, 4097), null);
assert.deepEqual(sourceSelection(2, target, 'A\r\n🦀', 2, 4), { revision:2,target,start:2,end:4,quote:'🦀' });
assert.equal(selectionLabel({kind:'task',phase:1,index:2}), 'Phase 2 · Task 3');
assert.match(selectionError('plan_changed'),/Select the current text/);

// Real renderer mapping, including repeated text inside hidden link URLs.
class Node {
  constructor(tag, text='') { this.tag=tag; this.nodeType=tag==='#text'?3:1; this.childNodes=[]; this.data=text; this.dataset={}; this.className=''; }
  append(...items) { for (const item of items) { if (item?.tag==='#fragment') { this.append(...item.childNodes); continue; } const node=typeof item==='string'?new Node('#text',item):item; node.parentElement=this; this.childNodes.push(node); } }
  set textContent(value) { this.childNodes=[]; this.append(String(value)); }
  get textContent() { return this.nodeType===3?this.data:this.childNodes.map(n=>n.textContent).join(''); }
  get firstChild() { return this.childNodes[0]; }
  get lastChild() { return this.childNodes.at(-1); }
  closest() { return this.dataset.planTarget?this:this.parentElement?.closest(); }
  contains(node) { return node===this || this.childNodes.some(child=>child.contains(node)); }
}
globalThis.document = {createElement:tag=>new Node(tag),createDocumentFragment:()=>new Node('#fragment'),createTextNode:text=>new Node('#text',text)};
const source = 'A **bold** and `code`\r\n\r\n- [label](https://example.com/next) next\n- 🦀';
const root = new Node('article');
const field=renderPlanText(new Node('div'),source,target,true); root.append(field);
const texts = node => node.nodeType===3?[node]:node.childNodes.flatMap(texts);
const leaves = texts(field);
for (const text of ['bold','code',' next','🦀']) {
  const node=leaves.find(n=>n.textContent===text);
  assert.ok(node,text);
  const selection=selectionFromRange({collapsed:false,startContainer:node,endContainer:node,startOffset:0,endOffset:text.length},7,root);
  assert.equal(selection.quote,text);
  assert.equal(selection.start,source.replace(/\r\n?/g,'\n').indexOf(text,text===' next'?source.indexOf('](https'):0));
}
const a=leaves.find(n=>n.textContent==='bold'), b=leaves.find(n=>n.textContent==='code');
assert.equal(selectionFromRange({collapsed:false,startContainer:a,endContainer:b,startOffset:0,endOffset:4},7,root).quote,'bold** and `code');
const synthetic = leaves.find(n=>n.textContent===' (example.com)');
assert.equal(selectionFromRange({collapsed:false,startContainer:synthetic,endContainer:synthetic,startOffset:0,endOffset:3},7,root),null);
const other=renderPlanText(new Node('p'),'Other',{kind:'title'}); root.append(other);
assert.equal(selectionFromRange({collapsed:false,startContainer:a,endContainer:other.firstChild,startOffset:0,endOffset:2},7,root),null);

// A table selection spans the original separators and Markdown markers,
// even when the visible cell value appears earlier in the document.
const tableSource = 'Use calc.py\r\n\r\nFile | Check\r\n--- | ---\r\n`calc.py` | **passed**';
const table = renderPlanText(new Node('div'), tableSource, target, true);
root.append(table);
const [file, check] = texts(table).slice(-2);
const selected = selectionFromRange({collapsed:false,startContainer:file,endContainer:check,startOffset:0,endOffset:6},7,root);
assert.equal(selected.quote, 'calc.py` | **passed');
assert.equal(selected.start, tableSource.replaceAll('\r\n','\n').lastIndexOf('calc.py'));
